# Flowy

Flowy, Windows için açık kaynaklı bir masaüstü müzik çalardır. Rust ve Slint ile yazılmıştır. Müzik kaynağı olarak YouTube Music kullanır. Hesap açmanız gerekmez.

## İndirme

Son sürüm [GitHub Sürümler sayfasında](https://github.com/alperensu/flowy/releases/latest). İki dosya var:

- **`Flowy_<sürüm>_x64-setup.exe` (önerilen):** Kurulum dosyası. Yönetici izni istemez, yalnız sizin kullanıcınıza `%LOCALAPPDATA%\Flowy` altına kurar. Başlat menüsüne ve masaüstüne kısayol ekler, "Uygulamalar ve özellikler" bölümünden kaldırılabilir.
- **`Flowy_<sürüm>_x64-portable.zip`:** Taşınabilir sürüm. Zip'i bir klasöre açıp `Flowy.exe` dosyasını çalıştırın. Yeni sürüm çıktığında kendini güncellemez; yeni zip'i elle indirmeniz gerekir.

Windows 10 veya 11 (64 bit) gerekir.

### "Windows bilgisayarınızı korudu" uyarısı

Flowy'nin kurulum dosyası kod imzalama sertifikasıyla imzalı değil. Bu yüzden Windows SmartScreen ilk açılışta uyarı gösterebilir. Devam etmek için **Daha fazla bilgi → Yine de çalıştır** seçeneklerine tıklayın.

Dosyanın sürüm sayfasındaki dosyayla aynı olduğunu doğrulamak için SHA-256 özetini karşılaştırabilirsiniz:

```powershell
Get-FileHash .\Flowy_<sürüm>_x64-setup.exe -Algorithm SHA256
```

## Özellikler

- YouTube Music'te şarkı ve video arama; sanatçı, albüm ve çalma listesi sayfaları
- Spotify ve YouTube çalma listelerini hesap açmadan aktarma (Kütüphane → Liste aktar ya da Ctrl+K'ya bağlantıyı yapıştırın). Spotify'ın hesapsız yolu bir listenin en fazla ilk 100 şarkısını verir.
- Otomatik güncelleme: yeni sürüm arka planda indirilir, imzası doğrulanır ve kurmadan önce sorulur (yalnız kurulum dosyasıyla yüklenen sürümde).
- Şimdi çalıyor ekranı ve LRCLIB'den gelen şarkı sözleri
- Çalma sırası: sıradakileri taşıma, kaldırma ve temizleme
- Kütüphane: beğenilen şarkılar, yerel çalma listeleri, filtreleme ve sıralama
- Hızlı arama paleti (Ctrl+K)
- Şarkılar arası geçiş (crossfade) ve ses düzeyini eşitleme
- Uyku zamanlayıcısı
- İsteğe bağlı arama kişiselleştirmesi (yalnız bilgisayarınızdaki dinleme geçmişine göre) ve gizli oturum
- Mica ya da Acrylic saydamlık efektleri; OpenGL açılamayan bilgisayarlarda yazılımla çizim

## Gizlilik

- Flowy'nin kendi sunucusu yok; hesap, analiz ya da telemetri yok.
- Dinleme geçmişi, kütüphane ve ayarlar yalnız bilgisayarınızda tutulur: veritabanı `%APPDATA%\Flowy`, önbellekler `%LOCALAPPDATA%\Flowy` altında.
- Uygulama arama ve çalma için YouTube Music'e, şarkı sözleri için LRCLIB'e bağlanır. Bu hizmetler kendi gizlilik koşullarına tabidir.
- Flowy, YouTube Music isteklerinin ülke ve dil ayarını Windows'taki ülke/bölge seçimine göre belirler. Bölge okunamazsa Türkiye varsayılanı kullanılır.
- Yeni sürüm denetimi için GitHub'a (api.github.com ve sürüm dosyaları) bağlanır; Ayarlar > Güncellemeler bölümünden otomatik güncelleme kapatılabilir. Çalma listesi aktarırken verdiğiniz Spotify/YouTube bağlantısı ilgili hizmete gönderilir.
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

## Geliştirme

- `FLOWY_DATA_DIR=<klasör>`: veritabanı (`flowy.db`) ve önbellekler (`images/`, `ytmusic/`) bu klasörde tutulur. Belirtilmezse veritabanı `%APPDATA%\Flowy`, önbellekler `%LOCALAPPDATA%\Flowy` altındadır. Elle ve demo denemelerinde gerçek kullanıcı verisine dokunmamak için geçici bir klasör verin.
- `--demo-play "sorgu"`: arar ve ilk sonuçları kısık seste (≤ %15) çalar; ölçüm ve ekran görüntüsü içindir. Yalnız geliştirme (debug) derlemesinde çalışır.
- `--demo-route <sayfa>`: açılışta bir sayfaya gider (`home`, `search:<sorgu>`, `library`, `artist:<kimlik>`, `album:<kimlik>`, `playlist:<kimlik|liked|local:N>`, `now`, `settings`, `queue`, `palette[:<sorgu>]`); `docs/design/shots/` ekran görüntüleri içindir. Yalnız geliştirme (debug) derlemesinde çalışır.
- `--software-fallback`: OpenGL başlatılamadığında uygulamanın kendini yeniden başlattığı bayrak. Yazılım çizimiyle açılır ve geri düşüş bildirimini gösterir. Kalıcı `ui.gl_failed` bayrağını bu bayrak değil, yalnız gerçek OpenGL başlatma hatası yazar; Ayarlar > Görünüm'deki "OpenGL'i yeniden dene" bayrağı siler.

## Lisans

GPL-3.0-or-later. Ayrıntılar için [LICENSE](LICENSE) dosyasına bakın.
