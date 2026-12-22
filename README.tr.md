<div align="center">

<picture>
  <source media="(prefers-color-scheme: dark)" srcset="assets/readme/banner-dark-tr.svg">
  <img alt="Flowy: Windows için reklamsız müzik. Hesap gerekmez." src="assets/readme/banner-light-tr.svg" width="100%">
</picture>

[English](README.md) · **Türkçe** · [Español](docs/i18n/README.es.md) · [Deutsch](docs/i18n/README.de.md) · [Português (BR)](docs/i18n/README.pt-BR.md) · [Français](docs/i18n/README.fr.md) · [Русский](docs/i18n/README.ru.md) · [日本語](docs/i18n/README.ja.md)

YouTube Music'i reklamsız, tarayıcı sekmesi ve hesap olmadan çalan bir Windows müzik çaları.<br>
Açık kaynak, Rust ile yazıldı ve her şeyi kendi bilgisayarınızda tutar.

[![Sürüm](https://img.shields.io/github/v/release/alperensu/flowy?style=flat-square&color=e6b980&label=s%C3%BCr%C3%BCm)](https://github.com/alperensu/flowy/releases/latest)
[![İndirme](https://img.shields.io/github/downloads/alperensu/flowy/total?style=flat-square&color=e6b980&label=indirme)](https://github.com/alperensu/flowy/releases)
[![Yıldız](https://img.shields.io/github/stars/alperensu/flowy?style=flat-square&color=e6b980&label=y%C4%B1ld%C4%B1z)](https://github.com/alperensu/flowy/stargazers)
[![Lisans](https://img.shields.io/badge/lisans-GPL--3.0--or--later-e6b980?style=flat-square)](LICENSE)
![Platform](https://img.shields.io/badge/platform-Windows%2010%20%7C%2011-e6b980?style=flat-square)
![Yapım](https://img.shields.io/badge/yap%C4%B1m-Rust%20%2B%20Slint-e6b980?style=flat-square)
![Arayüz](https://img.shields.io/badge/aray%C3%BCz-T%C3%BCrk%C3%A7e-e6b980?style=flat-square)

<a href="https://github.com/alperensu/flowy/releases/latest"><img alt="Windows için indir" height="56" src="https://img.shields.io/badge/Windows%20i%C3%A7in%20%C4%B0ndir-kurulum%20ya%20da%20ta%C5%9F%C4%B1nabilir-e6b980?style=for-the-badge&logo=windows&logoColor=0e0f13&labelColor=0e0f13"></a>

[Neden Flowy](#neden-flowy) · [Özellikler](#özellikler) · [Kurulum](#kurulum) · [Kısayollar](#klavye-kısayolları) · [Gizlilik](#gizlilik) · [SSS](#sık-sorulan-sorular) · [Yol haritası](#yol-haritası) · [Derleme](#kaynaktan-derleme)

<br>

<img alt="Flowy ana sayfası, örnek verilerle" src="assets/readme/home.webp" width="100%">

<sub>Bu README'deki bütün ekran görüntüleri Flowy'nin kendi başsız test koşumuyla, uydurma örnek verilerle çizilmiştir: hayali sanatçılar, şarkılar ve kodla üretilmiş kapaklar.</sub>

</div>

## Neden Flowy

- **Reklam yok, hesap yok.** Flowy müzik kataloğunu YouTube Music'ten alır ve yerel bir pencerede çalar. Kaydolacak ya da ödeyecek bir şey yok. Giriş yapmak isteğe bağlıdır; örneğin YouTube Music'teki beğendiklerinizi ve çalma listelerinizi taşımak için.
- **Verileriniz sizde kalır.** Geçmişiniz, kütüphaneniz ve ayarlarınız yerel bir veritabanındadır. Analiz ya da izleme yok. Müzik istekleri dışında bilgisayarınızdan çıkan her şey isteğe bağlıdır: anonim bir dinlenme sayacı ve çökme raporları; ikisi de siz evet demeden kapalıdır ([Gizlilik](#gizlilik)).
- **Gerçek bir masaüstü uygulaması.** Rust ve [Slint](https://slint.dev); içinde tarayıcı motoru yok. Oyun çalışırken müziği sürdüren bir oyun modu, performans ön ayarları ve OpenGL'in açılmadığı bilgisayarlar için yazılımla çizim yedeği var.
- **Dinlemek için yapıldı.** 10 bantlı ekolayzır, şarkılar arası geçiş, eşzamanlı sözler, yerelde akor tanıma, akıllı karıştırma, çevrimdışı indirme ve hızlı arama paleti hazır gelir.

## Özellikler

<table>
  <tr>
    <td width="50%" valign="top">
      <img alt="Ana sayfa" src="assets/readme/home.webp"><br>
      <b>Kişiselleştirilmiş ana sayfa</b><br>
      Raflar, bilgisayarınızdan çıkmayan dinleme geçmişinize göre şekillenir. İsterseniz genel listelere geçer ya da görmek istemediğiniz sanatçıları gizlersiniz.
    </td>
    <td width="50%" valign="top">
      <img alt="İlk açılış seçicisi" src="assets/readme/onboarding.webp"><br>
      <b>Bir başlangıç noktası seçin</b><br>
      Yeni kurulumda birkaç tür ve sanatçı seçersiniz ya da geçersiniz. Dinledikçe kendi geçmişiniz devralır.
    </td>
  </tr>
  <tr>
    <td width="50%" valign="top">
      <img alt="Yerel çalma listesi" src="assets/readme/playlist.webp"><br>
      <b>Yerel çalma listeleri ve sürükle-bırak</b><br>
      Şarkıları kenar çubuğundaki bir listeye, çalma sırasına ya da çalar çubuğuna sürükleyin. Filtreleyin, sıralayın, sürükleyerek yeniden dizin.
    </td>
    <td width="50%" valign="top">
      <img alt="Şimdi çalıyor ve eşzamanlı sözler" src="assets/readme/now-playing.webp"><br>
      <b>Eşzamanlı sözler</b><br>
      LRCLIB'den zamanlı şarkı sözleri, tam ekran kipi ve yarım saniyelik adımlarla ayarlanabilen söz kayması.
    </td>
  </tr>
  <tr>
    <td width="50%" valign="top">
      <img alt="Akor ve enstrüman paneli" src="assets/readme/chords.webp"><br>
      <b>Akor ve enstrüman paneli</b><br>
      Akor ve ton sesten yerelde tanınır, ağ kullanılmaz. Gitar, ukulele ve piyano diyagramları, transpoze ve kapo.
    </td>
    <td width="50%" valign="top">
      <img alt="Akıllı karıştırma önerisi olan çalma sırası" src="assets/readme/queue.webp"><br>
      <b>Çalma sırası ve akıllı karıştırma</b><br>
      Karıştır düğmesi Kapalı, Karıştır ve Akıllı karıştır arasında döner. Akıllı karıştırma önerilen şarkıları sıraya katar ve öneri olarak işaretler.
    </td>
  </tr>
  <tr>
    <td width="50%" valign="top">
      <img alt="Hızlı arama paleti" src="assets/readme/palette.webp"><br>
      <b>Hızlı arama</b><br>
      Her yerden Ctrl+K ile bir şarkıya, sanatçıya, albüme ya da çalma listesine atlayın.
    </td>
    <td width="50%" valign="top">
      <img alt="İstatistikli sanatçı sayfası" src="assets/readme/artist.webp"><br>
      <b>İstatistikli sanatçı sayfaları</b><br>
      Herkese açık dinleyici sayıları, isteğe bağlı Flowy dinlenme sayısı ve bilgisayarınızda hesaplanan kendi dinleme istatistikleriniz.
    </td>
  </tr>
  <tr>
    <td width="50%" valign="top">
      <img alt="Ekolayzır ayarları" src="assets/readme/settings-audio.webp"><br>
      <b>10 bantlı ekolayzır</b><br>
      Hazır ayarlar, ön yükseltici ve canlı frekans eğrisi. Ayrıca geçiş (crossfade), ses düzeyi eşitleme, sessizliği atlama ve uyku zamanlayıcısı.
    </td>
    <td width="50%" valign="top">
      <img alt="Görünüm ayarları" src="assets/readme/settings-appearance.webp"><br>
      <b>Ayarlanabilir görünüm</b><br>
      Kapaktan ya da hazır paletten vurgu rengi, Windows 11'de Mica veya Acrylic pencere zemini, yazı boyutu, yoğunluk ve kapak köşeleri.
    </td>
  </tr>
</table>

Ayrıca: şarkı, video, sanatçı, albüm ve çalma listesi arama ve gezinme; beğenilen şarkılar; kalite seçimli indirme ve çevrimdışı dinleme; Spotify ve YouTube çalma listelerini bağlantı yapıştırarak aktarma; Discord Rich Presence, ListenBrainz ve Last.fm scrobble (Last.fm için kendi API anahtarınızı girersiniz); Windows medya denetimleri ve görev çubuğu düğmeleri; gizli oturum; kurulum sürümünde imzalı otomatik güncelleme.

<details>
<summary><b>Özelliklerin tam listesi</b></summary>

- **Arama ve gezinme:** YouTube Music'te şarkı ve video arama; sanatçı, albüm ve çalma listesi sayfaları.
- **Kişiselleştirilmiş ana sayfa:** ana sayfa dinleme geçmişinize göre şekillenebilir. Geçmiş bilgisayarınızdan çıkmaz. İsterseniz genel listelere geçebilir ya da görmek istemediğiniz sanatçıları gizleyebilirsiniz.
- **Oynatma:** şimdi çalıyor ekranı, LRCLIB'den şarkı sözleri, yeniden sıralanabilir çalma sırası, şarkılar arası geçiş (crossfade), ses düzeyini eşitleme, sessizliği atlama ve uyku zamanlayıcısı.
- **10 bantlı ekolayzır:** hazır ayarlar ve ön yükselticiyle.
- **Akıllı karıştırma:** önerilen şarkıları sıraya katar; normal karıştırma da yakın zamanda çalınanları ve art arda aynı sanatçıyı geriye iter.
- **İndirme ve çevrimdışı dinleme:** şarkıları isteyerek indirin, kaliteyi seçin, bağlantı olmadan dinleyin.
- **Akor ve enstrüman paneli:** akor ve ton sesten yerelde tanınır (ağ kullanılmaz); gitar, ukulele ve piyano diyagramları, transpoze ve kapo.
- **Kütüphane:** beğenilen şarkılar, yerel çalma listeleri, filtreleme ve sıralama; hızlı arama paleti (Ctrl+K).
- **Aktarma:** Spotify ve YouTube çalma listelerini bağlantı yapıştırarak aktarın (Kütüphane → Liste aktar). Spotify'ın hesapsız yolu bir listenin en fazla ilk 100 şarkısını verir; listenin tamamını Spotify'dan kopyalayarak aktarabilirsiniz. "Dosyadan aktar" Exportify CSV, Apple Music / iTunes kitaplık XML'i, M3U/M3U8, metin listelerini (her satır "Sanatçı - Şarkı", sıra fark etmez, yapıştırılabilir) ve Spotify veri arşivini okur; dosyalar yalnız cihazınızda okunur, yarım kalan aktarma sürdürülebilir. Giriş yaparak YouTube Music profilinizi de (beğenilenler ve çalma listeleri) aktarabilirsiniz.
- **Bağlantılar:** Discord Rich Presence, ListenBrainz ve Last.fm scrobble (Last.fm için kendi API anahtarınızı girersiniz).
- **Sanatçı istatistikleri:** sanatçı sayfalarında herkese açık veriler (MusicBrainz eşleşmesiyle Spotify aylık dinleyici) ve isteğe bağlı Flowy aylık dinlenme sayısı. Kendi dinleme istatistikleriniz bilgisayarınızda hesaplanır.
- **Oyun modu:** bir oyun çalışırken Flowy en az kaynakla çalışır, müzik sürer.
- **Performans ön ayarları:** Pil dostu, Dengeli ve Akıcı; ayrıca görsel efektleri kapatan hafif mod.
- **Görünüm:** özel başlık çubuğu, kapaktan vurgu rengi, Mica ya da Acrylic saydamlık; OpenGL açılamayan bilgisayarlarda yazılımla çizim.
- **Klavye kısayolları:** uygulamada F1 ya da Ctrl+/ ile tam liste açılır.
- **Gizli oturum** ve imza denetimli **otomatik güncelleme** (yalnız kurulum dosyasıyla yüklenen sürümde).

</details>

## Karşılaştırma

| | **Flowy** | YouTube Music (web, ücretsiz) | Spotify (ücretsiz) |
|---|---|---|---|
| Reklam | Yok | Var | Var |
| Çevrimdışı indirme | Var, ücretsiz | Yalnız Premium | Yalnız Premium |
| Dinlemek için hesap | Gerekmez | | Gerekir |
| Kaynak kodu | Açık, GPL-3.0-or-later | Kapalı | Kapalı |

Diğer sütunlar sağlayıcıların herkese açık ücretsiz katmanını anlatır; boş bırakılan hücrede bu README bir iddiada bulunmaz. Flowy bağımsız bir projedir; Google, YouTube veya Spotify ile bağlantısı yoktur, onlarca onaylanmamıştır. YouTube Music'ten okur ve onun erişilebilirliğini izler.

## Kurulum

Son sürüm [GitHub Sürümler sayfasında](https://github.com/alperensu/flowy/releases/latest). İki dosya var:

- **`Flowy_<sürüm>_x64-setup.exe` (önerilen):** Kurulum dosyası. Yönetici izni istemez, yalnız sizin kullanıcınıza `%LOCALAPPDATA%\Flowy` altına kurar. Başlat menüsüne ve masaüstüne kısayol ekler, "Uygulamalar ve özellikler" bölümünden kaldırılabilir.
- **`Flowy_<sürüm>_x64-portable.zip`:** Taşınabilir sürüm. Zip'i bir klasöre açıp `Flowy.exe` dosyasını çalıştırın. Yeni sürüm çıktığında kendini güncellemez; yeni zip'i elle indirmeniz gerekir.

Windows 10 veya 11 (64 bit) gerekir.

<details>
<summary><b>"Windows bilgisayarınızı korudu" uyarısı</b></summary>

<br>

Flowy'nin kurulum dosyası, ücretli bir Windows kod imzalama sertifikasıyla değil, Flowy'nin kendi güncelleme anahtarıyla (minisign / Ed25519) imzalıdır. Uygulama bir güncellemeyi kurmadan önce bu imzayı doğrular; ancak Windows bu anahtarı tanımadığı için SmartScreen kurulum dosyasını ilk açışta uyarı gösterebilir. Devam etmek için **Daha fazla bilgi → Yine de çalıştır** seçeneklerine tıklayın.

Dosyanın sürüm sayfasındaki dosyayla aynı olduğunu doğrulamak için SHA-256 özetini sürüm notlarındakiyle karşılaştırabilirsiniz:

```powershell
Get-FileHash .\Flowy_<sürüm>_x64-setup.exe -Algorithm SHA256
```

</details>

## Klavye kısayolları

Uygulamada **F1** ya da **Ctrl+/** ile bu liste açılır.

<details>
<summary><b>Bütün kısayollar</b></summary>

<br>

| Tuşlar | İşlev |
|---|---|
| `Ctrl` + `K` | Hızlı aramayı aç veya kapat |
| `F1` / `Ctrl` + `/` | Kısayolları aç veya kapat |
| `Alt` + `←` / `→` | Önceki / sonraki sayfa (fare geri ve ileri tuşları da çalışır) |
| `Esc` | Açık menüyü veya pencereyi kapat |
| `Boşluk` | Çal / duraklat |
| `Enter` | Odaktaki düğmeyi çalıştır, satırı çal |
| `Ctrl` + `→` / `←` | Sonraki / önceki şarkı |
| `Ctrl` + `↑` / `↓` | Sesi artır / azalt |
| `Shift` + `→` / `←` | 5 sn ileri / geri sar |
| `M` | Sesi kapat / aç |
| `Ctrl` + `S` | Karıştırma kipini döndür (Kapalı, Karıştır, Akıllı) |
| `↑` / `↓` | Hızlı arama sonuçlarında gezin |
| `Menü` / `Shift` + `F10` | Odaktaki öğenin menüsünü aç |
| `Alt` + `↑` / `↓` | Odaktaki çalma sırası öğesini taşı |
| `Delete` / `Backspace` | Odaktaki çalma sırası öğesini kaldır |
| `Ctrl` + `A` | Çalma sırasında ya da bir çalma listesinde tümünü seç |

</details>

## Gizlilik

- Verileriniz için Flowy'nin kendi sunucusu yok, hesap gerekmez. Analiz ya da izleme yok: müzik istekleri dışında bilgisayarınızdan çıkan her şey isteğe bağlıdır, anonim bir dinlenme sayacı ve çökme raporları; ikisi de siz evet demeden kapalıdır.
- Dinleme geçmişi, kütüphane ve ayarlar yalnız bilgisayarınızda tutulur: veritabanı `%APPDATA%\Flowy`, önbellekler `%LOCALAPPDATA%\Flowy` altında.
- Dinleme geçmişini Ayarlar > Gizlilik bölümünden silebilirsiniz; uygulamayı kaldırmak veri klasörlerine dokunmaz.

<details>
<summary><b>Gizlilik notlarının tamamı: kim kiminle konuşuyor</b></summary>

<br>

- Uygulama arama ve çalma için YouTube Music'e, şarkı sözleri için LRCLIB'e bağlanır. Bu hizmetler kendi gizlilik koşullarına tabidir. Sanatçı sayfaları, istatistikleri göstermek için MusicBrainz'e ve Spotify'ın herkese açık sayfalarına da bağlanabilir.
- Flowy, YouTube Music isteklerinin ülke ve dil ayarını Windows'taki ülke/bölge seçimine göre belirler. Bölge okunamazsa Türkiye varsayılanı kullanılır.
- Yeni sürüm denetimi için GitHub'a (api.github.com ve sürüm dosyaları) bağlanır; Ayarlar > Güncellemeler bölümünden otomatik güncelleme kapatılabilir. Çalma listesi aktarırken verdiğiniz Spotify/YouTube bağlantısı ilgili hizmete gönderilir.
- **İsteğe bağlı dinlenme sayacı:** Flowy sanatçı başına dinlenme sayabilir. Varsayılan olarak kapalıdır ve bir kez sorulur. Kabul ederseniz küçük bir Cloudflare Worker'a ([`services/sayac`](services/sayac)) yalnız sanatçının YouTube kanal kimliği ve isteğe bağlı olarak şarkının YouTube video kimliği gönderilir. IP adresi, kullanıcı aracısı ve hesap saklanmaz. Gizli oturumda hiçbir şey gönderilmez. Ayarlar'dan istediğiniz an kapatabilirsiniz.
- **Çökme ve donma raporları:** Ayarlar > Gizlilik'te üç durumlu bir seçenek var: Sor (varsayılan), Her zaman ve Asla. Rapor uygulama sürümünü, Windows sürümünü, hata iletisini ve son günlük satırlarını içerir. Klasörleriniz ve hesap bilgileriniz gönderilmez; bellek dökümleri bilgisayarınızda kalır.
- Discord, ListenBrainz ve Last.fm yalnız siz bağlarsanız veri alır. Belirteç gibi gizli değerler düz dosyada değil, Windows kimlik bilgisi deposunda tutulur. Gizli oturum bunlara hiçbir şey göndermez.
- Ayarlar'dan geri bildirim gönderirseniz puan, yazdığınız metin ve uygulama sürümü aynı Worker'a gider.
- Dinleme geçmişini Ayarlar > Gizlilik bölümünden silebilirsiniz.
- Uygulamayı kaldırmak bu veri klasörlerini silmez. Tamamen temizlemek için iki klasörü elle silin.

</details>

## Sık sorulan sorular

<details>
<summary><b>Gerçekten ücretsiz mi?</b></summary>

<br>

Evet. Flowy'de reklam, abonelik ya da ücretli katman yok. GPL-3.0-or-later lisanslı özgür yazılımdır.

</details>

<details>
<summary><b>Google ya da YouTube hesabı gerekir mi?</b></summary>

<br>

Hayır. Arama, gezinme ve çalma hesapsız çalışır. Giriş yapmak isteğe bağlıdır; örneğin YouTube Music profilinizi (beğenilenler ve çalma listeleri) aktarmak için. Spotify ya da YouTube çalma listelerini bağlantı yapıştırarak da aktarabilirsiniz.

</details>

<details>
<summary><b>Arayüz neden yalnız Türkçe?</b></summary>

<br>

Flowy Türkçe bir proje olarak başladı ve metinler doğrudan arayüz dosyalarının içine yazıldı. Henüz bir çeviri sistemi yok. Bunu eklemek [yol haritasında](#yol-haritası); bir dile destek vermek isteyenler için ilk adımı [CONTRIBUTING.md](CONTRIBUTING.md) anlatıyor.

</details>

<details>
<summary><b>macOS ya da Linux'ta çalışır mı?</b></summary>

<br>

Hayır. Flowy yalnız Windows 10 ve 11'i (64 bit) hedefler.

</details>

<details>
<summary><b>Çevrimdışı dinleyebilir miyim?</b></summary>

<br>

Evet. Şarkıları, albümleri ya da çalma listelerini kendiniz indirin, kaliteyi Ayarlar > İndirmeler'den seçin; bağlantı olmadan çalarlar. İstemediğiniz sürece hiçbir şey indirilmez.

</details>

<details>
<summary><b>Güncellemeler nasıl çalışır?</b></summary>

<br>

Kurulum sürümü yeni sürümler için GitHub'a bakar ve bir şey kurmadan önce imzayı doğrular. Bunu Ayarlar > Güncellemeler'den kapatabilirsiniz. Taşınabilir sürüm kendini hiç güncellemez.

</details>

<details>
<summary><b>Verilerim nerede, nasıl silerim?</b></summary>

<br>

Veritabanı `%APPDATA%\Flowy`, önbellekler `%LOCALAPPDATA%\Flowy` altındadır. Uygulamayı kaldırmak bunları bırakır; her şeyi silmek için iki klasörü elle silin. Dinleme geçmişini Ayarlar > Gizlilik'ten de temizleyebilirsiniz.

</details>

<details>
<summary><b>Windows bilgisayarımı korudu dedi. Dosya güvenli mi?</b></summary>

<br>

Kurulum dosyası ücretli bir Windows sertifikasıyla değil Flowy'nin kendi anahtarıyla imzalı; bu yüzden SmartScreen onu tanımaz. SHA-256 özetini sürüm notlarındakiyle karşılaştırma adımları için yukarıdaki [Kurulum](#kurulum) bölümüne bakın.

</details>

## Yol haritası

Bunlar planlanan ya da üzerinde çalışılan işlerdir. Hiçbiri henüz yayımlanmadı, sıra da söz değildir.

- [ ] **Liste başına karıştırma kipi:** her çalma listesi, albüm, sanatçı sayfası ve arama kendi Kapalı, Karıştır ya da Akıllı ayarını hatırlar.
- [ ] **Discord'da birlikte dinleme:** bir arkadaşın dinleme oturumuna Discord'dan katılın.
- [ ] **Jöle hareketi:** sürükleme kartları ve şarkı değişimi için daha yumuşak, yaylı bir animasyon dili; her animasyonun kendi anahtarı olacak.
- [ ] **Ayarlar yeniden tasarımı:** yeniden düzenlenmiş kategoriler ve daha fazla özelleştirme.
- [ ] **Uygulama içi çeviriler:** arayüz metinlerini çeviri kataloglarına taşıyıp uygulamayı daha çok dilde sunmak. Bkz. [CONTRIBUTING.md](CONTRIBUTING.md).

Fikirleriniz ve oylarınız [issue'larda](https://github.com/alperensu/flowy/issues) memnuniyetle karşılanır.

## Kaynaktan derleme

Gerekenler: Rust (kararlı sürüm, MSVC araç zinciri) ve Visual Studio Build Tools (C++ iş yükü).

```
cargo build --workspace
cargo test --workspace
cargo run -p flowy-app --release
```

Sürüm dosyaları (kurulum, taşınabilir zip, imza) için [docs/release.md](docs/release.md) belgesine bakın.

<details>
<summary><b>Geliştirme bayrakları ve ekran görüntüleri nasıl üretiliyor</b></summary>

<br>

- `FLOWY_DATA_DIR=<klasör>`: veritabanı (`flowy.db`) ve önbellekler (`images/`, `ytmusic/`) bu klasörde tutulur. Belirtilmezse veritabanı `%APPDATA%\Flowy`, önbellekler `%LOCALAPPDATA%\Flowy` altındadır. Elle ve demo denemelerinde gerçek kullanıcı verisine dokunmamak için geçici bir klasör verin.
- `--demo-play "sorgu"`: arar ve ilk sonuçları kısık seste (≤ %15) çalar; ölçüm ve ekran görüntüsü içindir. Yalnız geliştirme (debug) derlemesinde çalışır.
- `--demo-route <sayfa>`: açılışta bir sayfaya gider (`home`, `search:<sorgu>`, `library`, `artist:<kimlik>`, `album:<kimlik>`, `playlist:<kimlik|liked|local:N>`, `now`, `settings`, `queue`, `palette[:<sorgu>]`); `docs/design/shots/` ekran görüntüleri içindir. Yalnız geliştirme (debug) derlemesinde çalışır.
- `--software-fallback`: OpenGL başlatılamadığında uygulamanın kendini yeniden başlattığı bayrak. Yazılım çizimiyle açılır ve geri düşüş bildirimini gösterir. Kalıcı `ui.gl_failed` bayrağını bu bayrak değil, yalnız gerçek OpenGL başlatma hatası yazar; Ayarlar > Görünüm'deki "OpenGL'i yeniden dene" bayrağı siler.
- **Ekran görüntüleri:** `crates/flowy-app/tests/readme_shots.rs` gerçek arayüzü başsız yazılım çiziciyle ve uydurma örnek verilerle çizer; pencere açılmaz, kullanıcı verisi okunmaz. `FLOWY_README_DIR=<klasör> cargo test -p flowy-app --test readme_shots` ile çalıştırın, ardından `python scripts/readme-shots.py <klasör>` görüntüleri kırpıp sıkıştırarak `assets/readme/` içine yazar. Mica ve Acrylic işletim sistemi efektleridir, bu çizici onları çizemez; aynı nedenle çalma sırası ve hızlı arama görüntülerinde cam bulanıklığı kapalıdır.

</details>

## Katkıda bulunma

Hata bildirimleri, fikirler ve çekme istekleri (pull request) memnuniyetle karşılanır. **Çeviriler de memnuniyetle karşılanır**: hem bu README dosyaları hem de uygulama arayüzü için. Derleme, test ve değişiklik gönderme adımları için [CONTRIBUTING.md](CONTRIBUTING.md) dosyasına bakın (İngilizce). CI şunları çalıştırır: `cargo fmt --all --check`, `cargo clippy --workspace --all-targets -- -D warnings` ve `cargo test --workspace`.

## Yıldız geçmişi

<a href="https://star-history.com/#alperensu/flowy&Date">
  <picture>
    <source media="(prefers-color-scheme: dark)" srcset="https://api.star-history.com/svg?repos=alperensu/flowy&type=Date&theme=dark">
    <source media="(prefers-color-scheme: light)" srcset="https://api.star-history.com/svg?repos=alperensu/flowy&type=Date">
    <img alt="Yıldız geçmişi grafiği" src="https://api.star-history.com/svg?repos=alperensu/flowy&type=Date" width="600">
  </picture>
</a>

## Lisans

GPL-3.0-or-later. Ayrıntılar için [LICENSE](LICENSE) dosyasına bakın.

## Teşekkürler

Flowy, çok sayıda açık kaynak çalışmanın üzerinde duruyor:

- YouTube Music ile konuşmak için [RustyPipe](https://crates.io/crates/rustypipe).
- Arayüz için [Slint](https://slint.dev); Mica ve Acrylic pencere zeminleri için [window-vibrancy](https://crates.io/crates/window-vibrancy).
- Çözme için [Symphonia](https://crates.io/crates/symphonia), ses çıkışı için [cpal](https://crates.io/crates/cpal), yeniden örnekleme için [rubato](https://crates.io/crates/rubato).
- Akor analizi için [RustFFT](https://crates.io/crates/rustfft).
- Kütüphaneniz için [rusqlite](https://crates.io/crates/rusqlite) üzerinden [SQLite](https://www.sqlite.org).
- Güncelleme imzalarını denetlemek için [minisign-verify](https://crates.io/crates/minisign-verify).
- Eşzamanlı sözler için [LRCLIB](https://lrclib.net), sanatçı eşleştirmesi için [MusicBrainz](https://musicbrainz.org), scrobble için [ListenBrainz](https://listenbrainz.org) ve [Last.fm](https://www.last.fm).
- Simgeler için [Lucide](https://lucide.dev) (ISC lisansı).
