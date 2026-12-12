# Flowy gece paketi: hareket, performans hazır ayarları, ayrıntılı ayarlar, özel üst bar

Tarih: 2026-12-12. Sahibi: koordinatör (Claude). Kullanıcı isteği: her yerde "oha bunu bile mi düşünmüşler" dedirten animasyon, hazır performans modları (kafa karıştırmayan), çok ayrıntılı ayar menüsü, Windows'un sıkıcı başlık çubuğu yerine güzel bir üst bar (seçilebilir). RAM'den biraz ödünç verilebilir (referans: boşta 126 MB, çalarken 158 MB çalışma kümesi; hedef "Dengeli"de +%15'i geçmemek).

## 1. Hareket katmanı (önce bu yapılır; diğer her şey bunu okur)

- `ui/theme.slint` içine global `Motion` (tek kaynak):
  - `in-out property <int> level`: 0 = Kapalı, 1 = Sade, 2 = Dengeli (varsayılan), 3 = Gösterişli.
  - Türetilmiş süreler: `fast` (hover, basma: 0/90/120/140 ms), `base` (sayfa, panel: 0/160/220/280 ms), `slow` (arka plan, kapak geçişi: 0/240/420/600 ms), `stagger` (liste kademesi: 0/0/18/28 ms), `spring-ish` easing seçimi (`cubic-bezier(0.2, 0.9, 0.2, 1.0)` vb.).
  - `ambient` (bool): arka plan kapak bulanıklığı kayması, ritim nabzı, parıltılar yalnız seviye ≥2.
  - `reduce-motion`: Windows "animasyonları göster" kapalıysa başlangıçta seviye 1'e düşer (ayardan geçersiz kılınabilir).
- Kural: hiçbir `animate` doğrudan sabit süre kullanmaz; hepsi `Motion.fast/base/slow`. Seviye 0'da süre 0 → animasyon yok, RAM/CPU en düşük.

## 2. Performans hazır ayarları (Ayarlar'ın en üstünde, 4 büyük kart)

| Hazır ayar | Hareket | Saydamlık | Arka plan kapak bulanıklığı | Görsel önbellek | Ön yükleme | Açıklama |
|---|---|---|---|---|---|---|
| Pil dostu | Kapalı | Yok (düz renk) | Kapalı | küçük (64 MB disk, 40 bellekte) | yalnız sıradaki şarkı adresi | "En az pil ve bellek" |
| Dengeli (varsayılan) | Dengeli | Mica | Açık, düşük çözünürlük | orta | sıradaki şarkının ilk parçası | "Çoğu bilgisayar için" |
| Akıcı | Gösterişli | Mica/Acrylic | Açık | büyük | sıradaki 2 şarkı | "Güçlü bilgisayarlar için, en canlı görünüm" |
| Özel | kullanıcı seçimi | | | | | Herhangi bir alt ayar değişince otomatik "Özel"e geçer |

- Her kartta küçük canlı önizleme (minik animasyonlu nokta/kart) + tahmini bellek etiketi ("~130 MB" gibi, ölçüme dayalı sabit değer; uydurma yok: ölçülemeyen değer gösterilmez).
- Hazır ayar tek dokunuşta alt ayarları yazar; alt ayarlar "Ayrıntılı ayarlar" altında görünür.

## 3. Ayrıntılı ayar menüsü

Sol tarafta kategori listesi (arama kutusu üstte: ayar adına göre filtreler, eşleşen ayara kaydırır ve vurgular), sağda kategori içeriği:
- **Görünüm:** tema (koyu/açık/sistem), vurgu rengi (hazır paletten + "kapaktan al"), saydamlık türü (Yok/Mica/Acrylic), üst bar stili (Flowy/Windows), yazı boyutu ölçeği (90–120%), yoğunluk (rahat/sıkı), kapak köşe yuvarlaklığı.
- **Hareket:** seviye (4), sayfa geçişi stili, liste kademeli giriş aç/kapa, arka plan canlılığı, ritim nabzı, "Windows animasyon ayarını izle".
- **Oynatma:** crossfade (süre), boşlukları atla (sessizlik algılama: varsa), ses eşitleme, oynatma hızı yok (müzikte gereksiz), başlangıçta son kuyruğu geri yükle, liste bitince benzerlerle devam et (radyo), aynı şarkıya tıklayınca baştan başlat/duraklat davranışı.
- **Ses:** çıkış aygıtı seçimi (listeden), ses seviyesi adımı, sessize alınca duraklat, ses kalitesi tercihi (en iyi / veri tasarrufu).
- **Kütüphane ve önbellek:** önbellek sınırı (0.5/1/2/5/10 GB), önbelleği temizle (boyut gösterilir), indirme klasörü, indirme kalitesi.
- **Sözler:** varsayılan açık/kapalı, yazı boyutu, senkron vurgu animasyonu.
- **Bildirimler ve sistem:** Windows medya denetimleri, görev çubuğu düğmeleri, kapatınca tepsiye küçült (varsa), başlangıçta açıl.
- **Gizlilik:** kişiselleştirme, gizli oturum, geçmişi temizle, istatistikleri temizle.
- **Hesap:** YouTube girişi.
- **Güncellemeler:** mevcut bölüm.
- **Gelişmiş:** donanım hızlandırma (yazılım çizimine zorla), günlük dosyası aç/kapa, veri klasörünü aç, ayarları sıfırla, ayarları dışa/içe aktar (JSON).
- Yalnız gerçekten çalışan ayarlar eklenir. Henüz arkasında kod olmayan bir ayar konmaz (sahte düğme yasağı).

## 4. Özel üst bar

- Ayar: `appearance.titlebar = flowy | windows` (varsayılan `flowy`). `windows` mevcut davranış (24a9ca0).
- `flowy`: Slint `no-frame` değil; winit ile `decorations(false)` yerine **DWM genişletilmiş istemci alanı** yaklaşımı tercih edilir ki Windows 11 yaslama (Snap Layouts) korunur: WM_NCCALCSIZE ile üst çerçeve istemciye alınır, WM_NCHITTEST ile sürükleme alanı = üst barın boş kısmı (HTCAPTION), düğme bölgesi büyüt düğmesi için HTMAXBUTTON (Snap Layouts açılır), kenarlar HTLEFT/HTRIGHT/HTTOP... yeniden boyutlandırma korunur. Mica/Acrylic devam eder.
- Görünüm: 40 px yükseklik, solda boş (logo zaten yan menüde), ortada isteğe bağlı küçük "şu an çalan" kayan yazı (ayar), sağda üç düğme: yuvarlatılmış hap arka planlı, hover'da yumuşak dolgu, kapat düğmesinde kırmızıya akan renk, simgeler 10 px çizgi; büyütülünce simge değişimi animasyonlu.
- Çift tıklama büyüt/geri al, sağ tıklama sistem menüsü (GetSystemMenu + TrackPopupMenu).
- Doğrulama: yaslama, büyüt, kenardan boyutlandırma, DPI %100/%150, çoklu monitör — canlı pencerede (ekran görüntüsü yetmez).

## 5. Animasyon kataloğu ("oha" anları; hepsi Motion seviyesine bağlı)

Öncelik sırasıyla:
1. Sayfa geçişleri: yeni sayfa 12 px yukarıdan solarak gelir, eski hızla söner; geri gidince ters yön.
2. Liste ve ızgara kademeli girişi (ilk 12 öğe, stagger).
3. Oynat düğmesi: oynat↔duraklat simge morfu (iki çubuk ↔ üçgen dönüşümü, ölçek + döndürme), basınca yaylanma.
4. Çalan satır: eşitleyici çubukları (3 çubuk, rastgele değil sinüs tabanlı, duraklatınca yumuşakça iner).
5. Kapak değişimi: eski kapak küçülüp kayar, yeni kapak ölçekle gelir; arka plan bulanıklığı çapraz geçişle.
6. Beğen kalbi: dolarken patlama halkası + minik parçacıklar (6 nokta).
7. İlerleme çubuğu: hover'da kalınlaşır, tutamaç ölçeklenir, sürüklerken zaman balonu.
8. Ses kaydırıcısı: simge seviyeye göre dalga sayısını değiştirir.
9. Kuyruk/sözler paneli: yaylı kayarak açılır; sözlerde aktif satır büyür ve parlar, geçmiş satırlar söner.
10. Toast/bildirim: aşağıdan yay ile gelir, ilerleme şeridiyle kaybolur.
11. Hover kart kalkışı (2 px yukarı + gölge), kapak üzerinde oynat düğmesi aşağıdan belirir.
12. Ctrl+K paleti: arka plan bulanıklaşarak kararır, palet ölçek 0.97→1.
13. Arama sonuçları: sekme alt çizgisi seçilen sekmeye kayar.
14. Ayarlar: kategori değişiminde içerik kayması, anahtar (toggle) topu yaylı.
15. Boş durumlar: hafif nefes alan simge.
16. Uygulama açılışı: logo dalgası çizilir (≤600 ms, bir kez).

## 6. Hata: çalan listenin oynat düğmesi

Bir liste/albüm/sanatçı sayfasındaki büyük oynat düğmesi: o kaynak zaten çalıyorsa (kuyruk kaynağı aynı) basınca **duraklat/devam** eder, baştan başlatmaz; simge duruma göre oynat/duraklat gösterir. Satırdaki şarkı çalıyorsa satırın oynat simgesi de duraklat olur. Kaynak kimliği: kuyruğun `source` alanı (yoksa eklenir).

## 7. Kabul

- `cargo fmt --all --check`, `cargo clippy --workspace --all-targets -- -D warnings`, `cargo test --workspace`.
- 1440×900 ve 900 genişlikte ekran görüntüleri (`docs/design/shots/gece-*.png`), her hazır ayar için.
- RAM: her hazır ayarda boşta ve çalarken çalışma kümesi ölçümü (rapora).
- Ayrı doğruluk ve güvenlik incelemesi (Codex Sol).
