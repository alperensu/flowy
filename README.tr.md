# Flowy

[English](README.md) · **Türkçe** · [Español](docs/i18n/README.es.md) · [Deutsch](docs/i18n/README.de.md) · [Português (BR)](docs/i18n/README.pt-BR.md) · [Français](docs/i18n/README.fr.md) · [Русский](docs/i18n/README.ru.md) · [日本語](docs/i18n/README.ja.md)

Flowy, Windows için reklamsız, hafif ve açık kaynaklı bir masaüstü müzik çalardır. Rust ve Slint ile yazılmıştır. Müzik kaynağı olarak YouTube Music kullanır. Hesap açmanız gerekmez.

> Uygulama arayüzü şu an yalnız Türkçedir. Arayüz çevirileri memnuniyetle karşılanır, bkz. [Katkıda bulunma](#katkıda-bulunma).

## Özellikler

- **Arama ve gezinme:** YouTube Music'te şarkı ve video arama; sanatçı, albüm ve çalma listesi sayfaları.
- **Kişiselleştirilmiş ana sayfa:** ana sayfa dinleme geçmişinize göre şekillenebilir. Geçmiş bilgisayarınızdan çıkmaz. İsterseniz genel listelere geçebilir ya da görmek istemediğiniz sanatçıları gizleyebilirsiniz.
- **Oynatma:** şimdi çalıyor ekranı, LRCLIB'den şarkı sözleri, yeniden sıralanabilir çalma sırası, şarkılar arası geçiş (crossfade), ses düzeyini eşitleme, sessizliği atlama ve uyku zamanlayıcısı.
- **10 bantlı ekolayzır:** hazır ayarlar ve ön yükselticiyle.
- **Akıllı karıştırma:** önerilen şarkıları sıraya katar; normal karıştırma da yakın zamanda çalınanları ve art arda aynı sanatçıyı geriye iter.
- **İndirme ve çevrimdışı dinleme:** şarkıları isteyerek indirin, kaliteyi seçin, bağlantı olmadan dinleyin.
- **Akor ve enstrüman paneli:** akor ve ton sesten yerelde tanınır (ağ kullanılmaz); gitar, ukulele ve piyano diyagramları, transpoze ve kapo.
- **Kütüphane:** beğenilen şarkılar, yerel çalma listeleri, filtreleme ve sıralama; hızlı arama paleti (Ctrl+K).
- **Aktarma:** Spotify ve YouTube çalma listelerini bağlantı yapıştırarak aktarın (Kütüphane → Liste aktar). Spotify'ın hesapsız yolu bir listenin en fazla ilk 100 şarkısını verir; listenin tamamını Spotify'dan kopyalayarak aktarabilirsiniz. Giriş yaparak YouTube Music profilinizi de (beğenilenler ve çalma listeleri) aktarabilirsiniz.
- **Bağlantılar:** Discord Rich Presence, ListenBrainz ve Last.fm scrobble (Last.fm için kendi API anahtarınızı girersiniz).
- **Sanatçı istatistikleri:** sanatçı sayfalarında herkese açık veriler (MusicBrainz eşleşmesiyle Spotify aylık dinleyici) ve isteğe bağlı Flowy aylık dinlenme sayısı. Kendi dinleme istatistikleriniz bilgisayarınızda hesaplanır.
- **Oyun modu:** bir oyun çalışırken Flowy en az kaynakla çalışır, müzik sürer.
- **Performans ön ayarları:** Pil dostu, Dengeli ve Akıcı; ayrıca görsel efektleri kapatan hafif mod.
- **Görünüm:** özel başlık çubuğu, kapaktan vurgu rengi, Mica ya da Acrylic saydamlık; OpenGL açılamayan bilgisayarlarda yazılımla çizim.
- **Klavye kısayolları:** uygulamada F1 ya da Ctrl+/ ile tam liste açılır.
- **Gizli oturum** ve imza denetimli **otomatik güncelleme** (yalnız kurulum dosyasıyla yüklenen sürümde).

## İndirme

Son sürüm [GitHub Sürümler sayfasında](https://github.com/alperensu/flowy/releases/latest). İki dosya var:

- **`Flowy_<sürüm>_x64-setup.exe` (önerilen):** Kurulum dosyası. Yönetici izni istemez, yalnız sizin kullanıcınıza `%LOCALAPPDATA%\Flowy` altına kurar. Başlat menüsüne ve masaüstüne kısayol ekler, "Uygulamalar ve özellikler" bölümünden kaldırılabilir.
- **`Flowy_<sürüm>_x64-portable.zip`:** Taşınabilir sürüm. Zip'i bir klasöre açıp `Flowy.exe` dosyasını çalıştırın. Yeni sürüm çıktığında kendini güncellemez; yeni zip'i elle indirmeniz gerekir.

Windows 10 veya 11 (64 bit) gerekir.

### "Windows bilgisayarınızı korudu" uyarısı

Flowy'nin kurulum dosyası, ücretli bir Windows kod imzalama sertifikasıyla değil, Flowy'nin kendi güncelleme anahtarıyla (minisign / Ed25519) imzalıdır. Uygulama bir güncellemeyi kurmadan önce bu imzayı doğrular; ancak Windows bu anahtarı tanımadığı için SmartScreen kurulum dosyasını ilk açışta uyarı gösterebilir. Devam etmek için **Daha fazla bilgi → Yine de çalıştır** seçeneklerine tıklayın.

Dosyanın sürüm sayfasındaki dosyayla aynı olduğunu doğrulamak için SHA-256 özetini sürüm notlarındakiyle karşılaştırabilirsiniz:

```powershell
Get-FileHash .\Flowy_<sürüm>_x64-setup.exe -Algorithm SHA256
```

## Gizlilik

- Verileriniz için Flowy'nin kendi sunucusu yok; hesap, analiz ya da telemetri yok.
- Dinleme geçmişi, kütüphane ve ayarlar yalnız bilgisayarınızda tutulur: veritabanı `%APPDATA%\Flowy`, önbellekler `%LOCALAPPDATA%\Flowy` altında.
- Uygulama arama ve çalma için YouTube Music'e, şarkı sözleri için LRCLIB'e bağlanır. Bu hizmetler kendi gizlilik koşullarına tabidir. Sanatçı sayfaları, istatistikleri göstermek için MusicBrainz'e ve Spotify'ın herkese açık sayfalarına da bağlanabilir.
- Flowy, YouTube Music isteklerinin ülke ve dil ayarını Windows'taki ülke/bölge seçimine göre belirler. Bölge okunamazsa Türkiye varsayılanı kullanılır.
- Yeni sürüm denetimi için GitHub'a (api.github.com ve sürüm dosyaları) bağlanır; Ayarlar > Güncellemeler bölümünden otomatik güncelleme kapatılabilir. Çalma listesi aktarırken verdiğiniz Spotify/YouTube bağlantısı ilgili hizmete gönderilir.
- **İsteğe bağlı dinlenme sayacı:** Flowy sanatçı başına dinlenme sayabilir. Varsayılan olarak kapalıdır ve bir kez sorulur. Kabul ederseniz küçük bir Cloudflare Worker'a ([`services/sayac`](services/sayac)) yalnız sanatçının YouTube kanal kimliği ve isteğe bağlı olarak şarkının YouTube video kimliği gönderilir. IP adresi, kullanıcı aracısı ve hesap saklanmaz. Gizli oturumda hiçbir şey gönderilmez. Ayarlar'dan istediğiniz an kapatabilirsiniz.
- Discord, ListenBrainz ve Last.fm yalnız siz bağlarsanız veri alır. Belirteç gibi gizli değerler düz dosyada değil, Windows kimlik bilgisi deposunda tutulur. Gizli oturum bunlara hiçbir şey göndermez.
- Ayarlar'dan geri bildirim gönderirseniz puan, yazdığınız metin ve uygulama sürümü aynı Worker'a gider.
- Dinleme geçmişini Ayarlar > Gizlilik bölümünden silebilirsiniz.
- Uygulamayı kaldırmak bu veri klasörlerini silmez. Tamamen temizlemek için iki klasörü elle silin.

## Kaynaktan derleme

Gerekenler: Rust (kararlı sürüm, MSVC araç zinciri) ve Visual Studio Build Tools (C++ iş yükü).

```
cargo build --workspace
cargo test --workspace
cargo run -p flowy-app --release
```

Sürüm dosyaları (kurulum, taşınabilir zip, imza) için [docs/release.md](docs/release.md) belgesine bakın.

### Geliştirme

- `FLOWY_DATA_DIR=<klasör>`: veritabanı (`flowy.db`) ve önbellekler (`images/`, `ytmusic/`) bu klasörde tutulur. Belirtilmezse veritabanı `%APPDATA%\Flowy`, önbellekler `%LOCALAPPDATA%\Flowy` altındadır. Elle ve demo denemelerinde gerçek kullanıcı verisine dokunmamak için geçici bir klasör verin.
- `--demo-play "sorgu"`: arar ve ilk sonuçları kısık seste (≤ %15) çalar; ölçüm ve ekran görüntüsü içindir. Yalnız geliştirme (debug) derlemesinde çalışır.
- `--demo-route <sayfa>`: açılışta bir sayfaya gider (`home`, `search:<sorgu>`, `library`, `artist:<kimlik>`, `album:<kimlik>`, `playlist:<kimlik|liked|local:N>`, `now`, `settings`, `queue`, `palette[:<sorgu>]`); `docs/design/shots/` ekran görüntüleri içindir. Yalnız geliştirme (debug) derlemesinde çalışır.
- `--software-fallback`: OpenGL başlatılamadığında uygulamanın kendini yeniden başlattığı bayrak. Yazılım çizimiyle açılır ve geri düşüş bildirimini gösterir. Kalıcı `ui.gl_failed` bayrağını bu bayrak değil, yalnız gerçek OpenGL başlatma hatası yazar; Ayarlar > Görünüm'deki "OpenGL'i yeniden dene" bayrağı siler.

## Katkıda bulunma

Hata bildirimleri, fikirler ve çekme istekleri (pull request) memnuniyetle karşılanır. **Çeviriler de memnuniyetle karşılanır**: hem bu README dosyaları hem de uygulama arayüzü için. Derleme, test ve değişiklik gönderme adımları için [CONTRIBUTING.md](CONTRIBUTING.md) dosyasına bakın (İngilizce). CI şunları çalıştırır: `cargo fmt --all --check`, `cargo clippy --workspace --all-targets -- -D warnings` ve `cargo test --workspace`.

## Lisans

GPL-3.0-or-later. Ayrıntılar için [LICENSE](LICENSE) dosyasına bakın.
