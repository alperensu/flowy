<div align="center">

<picture>
  <source media="(prefers-color-scheme: dark)" srcset="assets/readme/banner-dark-tr.svg">
  <img alt="Flowy: Windows ve Android için reklamsız müzik. Hesap gerekmez." src="assets/readme/banner-light-tr.svg" width="100%">
</picture>

[English](README.md) · **Türkçe** · [Español](docs/i18n/README.es.md) · [Deutsch](docs/i18n/README.de.md) · [Português (BR)](docs/i18n/README.pt-BR.md) · [Français](docs/i18n/README.fr.md) · [Русский](docs/i18n/README.ru.md) · [日本語](docs/i18n/README.ja.md)

YouTube Music'i reklamsız, tarayıcı sekmesi ve hesap olmadan çalan, Windows ve Android için bir müzik çalar.<br>
Telefonunuzu bilgisayarınızla eşleştirin; ev ağınız üzerinden, araya bir bulut sunucusu girmeden tek bir kütüphaneyi paylaşırlar.<br>
Açık kaynak, Rust ile yazıldı ve her şeyi kendi cihazlarınızda tutar.

[![Sürüm](https://img.shields.io/github/v/release/alperensu/flowy?style=flat-square&color=ff8a72&label=s%C3%BCr%C3%BCm)](https://github.com/alperensu/flowy/releases/latest)
[![İndirme](https://img.shields.io/github/downloads/alperensu/flowy/total?style=flat-square&color=ff8a72&label=indirme)](https://github.com/alperensu/flowy/releases)
[![Yıldız](https://img.shields.io/github/stars/alperensu/flowy?style=flat-square&color=ff8a72&label=y%C4%B1ld%C4%B1z)](https://github.com/alperensu/flowy/stargazers)
[![Lisans](https://img.shields.io/badge/lisans-GPL--3.0--or--later-ff8a72?style=flat-square)](LICENSE)
![Platform](https://img.shields.io/badge/platform-Windows%2010%20%7C%2011%20%C2%B7%20Android%208%2B-ff8a72?style=flat-square)
![Yapım](https://img.shields.io/badge/yap%C4%B1m-Rust%20%2B%20Slint-ff8a72?style=flat-square)
![Arayüz](https://img.shields.io/badge/aray%C3%BCz-8%20dil-ff8a72?style=flat-square)

<a href="https://github.com/alperensu/flowy/releases/latest"><img alt="Windows için indir" height="56" src="https://img.shields.io/badge/Windows%20i%C3%A7in%20%C4%B0ndir-kurulum%20ya%20da%20ta%C5%9F%C4%B1nabilir-ff8a72?style=for-the-badge&logo=windows&logoColor=0e0f13&labelColor=0e0f13"></a>
<a href="#android"><img alt="Android uygulamasını edin" height="56" src="https://img.shields.io/badge/Android-GitHub%27dan%20APK-ff8a72?style=for-the-badge&logo=android&logoColor=0e0f13&labelColor=0e0f13"></a>

[Neden Flowy](#neden-flowy) · [Temalar](#temalar) · [Özellikler](#özellikler) · [Telefon ve bilgisayar](#telefon-ve-bilgisayar) · [Kurulum](#kurulum) · [Kısayollar](#klavye-kısayolları) · [Gizlilik](#gizlilik) · [SSS](#sık-sorulan-sorular) · [Yol haritası](#yol-haritası) · [Derleme](#kaynaktan-derleme)

<br>

<img alt="Flowy ana sayfası, örnek verilerle" src="assets/readme/home.webp" width="100%">

<sub>Bu README'deki bütün ekran görüntüleri Flowy'nin kendi başsız test koşumuyla, örnek verilerle ve kodla üretilmiş kapaklarla çizilmiştir; kimsenin kütüphanesinden alınmamıştır.</sub>

</div>

## Neden Flowy

- **Reklam yok, hesap yok.** Flowy müzik kataloğunu YouTube Music'ten alır ve yerel bir pencerede çalar. Kaydolacak ya da ödeyecek bir şey yok. Giriş yapmak isteğe bağlıdır; örneğin YouTube Music'teki beğendiklerinizi ve çalma listelerinizi taşımak için.
- **Telefonda ve bilgisayarda tek kütüphane.** Bir kez QR kodu okutun; ikisi tek hesap gibi davranır: listeler iki yönde birlikte güncellenir, beğeniler ortaktır, telefon bilgisayarın şarkılarını çalabilir ve çalmasını yönetebilir, kuyruğu bir cihazdan ötekine devredebilirsiniz. Hepsi ev ağınızda, araya bulut sunucusu girmeden çalışır (cihazların aynı ağda olması gerekir; bkz. [Telefon ve bilgisayar](#telefon-ve-bilgisayar)).
- **Verileriniz sizde kalır.** Geçmişiniz, kütüphaneniz ve ayarlarınız yerel bir veritabanındadır. Analiz ya da izleme yok. Müzik istekleri dışında cihazlarınızdan çıkan her şey isteğe bağlıdır: anonim bir dinlenme sayacı ve çökme raporları; ikisi de siz evet demeden kapalıdır ([Gizlilik](#gizlilik)).
- **Gerçek bir yerel uygulama.** Rust ve [Slint](https://slint.dev); içinde tarayıcı motoru yok. Windows'ta oyun çalışırken müziği sürdüren bir oyun modu, performans ön ayarları ve OpenGL'in açılmadığı bilgisayarlar için yazılımla çizim yedeği var.
- **Dinlemek için yapıldı.** 10 bantlı ekolayzır, şarkılar arası geçiş, eşzamanlı sözler, yerelde akor tanıma, akıllı karıştırma, çevrimdışı indirme, kendi müzik dosyalarınız ve hızlı arama paleti hazır gelir. Arayüz Türkçe, İngilizce, İspanyolca, Almanca, Portekizce (Brezilya), Fransızca, Rusça ve Japonca olarak sunulur.

## Temalar

Tema yalnız renkleri değil, bütün yerleşimi değiştirir. İlk kurulumda seçer, istediğiniz zaman Ayarlar > Görünüm'den değiştirirsiniz. Yeni kurulumda Plakçı seçili gelir; güncelleme, kullandığınız temayı değiştirmez.

<table>
  <tr>
    <td width="33%" valign="top"><img alt="Klasik" src="assets/readme/home.webp"><br><b>Klasik</b><br>Alıştığınız oynatıcı: kenar çubuğu, raflar ve altta çalma çubuğu. Açık ve koyu.</td>
    <td width="33%" valign="top"><img alt="Plakçı" src="assets/readme/theme-plakci.webp"><br><b>Plakçı</b><br>Bir plakçı dükkânı. Kasadaki kapakları karıştırın, listeleriniz rafta sırt sırta dursun, pikap dönsün.</td>
    <td width="33%" valign="top"><img alt="Sinema" src="assets/readme/theme-sinema.webp"><br><b>Sinema</b><br>Kapak bütün pencereyi kaplar, sözler üstünden akar, bütün düğmeler tek bir yüzen çubukta durur.</td>
  </tr>
</table>

**Hi-Fi**, ışıklı ekranı, ses düğmesi ve spektrum çubukları olan metal bir kabindir. Ekranı yeşil, kehribar, buz mavisi ya da kırmızı yanar.

**Flowfy** kitaplığınızı solda, çalan şarkıyı sağda tutar; vurgular yeşildir, sayfalar rengini kapaktan alır. **Simsiyah**, Klasik düzeninin tam siyah zeminli, ince çizgili, gölgesiz ve bulanıksız hâlidir. 0.6.4 ile gelen **Flowtube**, arama kutusunu üste, ince kitaplık sütununu sola, tam genişlikte çaları alta koyar; çalan sayfasında kapak, sıra ve sözlerle yan yanadır.

Her tema telefonda da var, her birinin kendi telefon düzeni var:

<img alt="Telefonda Klasik, Plakçı ve Sinema" src="assets/readme/phones.webp" width="100%">

## Özellikler

<table>
  <tr>
    <td width="50%" valign="top">
      <img alt="Ana sayfa" src="assets/readme/home.webp"><br>
      <b>Kişiselleştirilmiş ana sayfa</b><br>
      Raflar, kendi cihazlarınızda kalan dinleme geçmişinize göre şekillenir. İsterseniz genel listelere geçer ya da görmek istemediğiniz sanatçıları gizlersiniz.
    </td>
    <td width="50%" valign="top">
      <img alt="İlk kurulum, tema adımı" src="assets/readme/setup.webp"><br>
      <b>Bir kez ayarlayın</b><br>
      Yeni kurulumda dili, temayı ve birkaç sanatçıyı seçer, müziğinizi aktarır, telefonunuzu eşleştirirsiniz. Her adım geçilebilir.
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
      LRCLIB'den zamanlı şarkı sözleri, tam ekran kipi ve 0,1 saniyelik adımlarla ayarlanabilen söz kayması.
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

Ayrıca: şarkı, video, sanatçı, albüm ve çalma listesi arama ve gezinme; beğenilen şarkılar; kalite seçimli indirme ve çevrimdışı dinleme; kendi müzik dosyalarınızı çalma (MP3, FLAC, M4A, OGG, Opus, WAV); Spotify ve YouTube çalma listelerini bağlantı yapıştırarak aktarma; Discord Rich Presence, ListenBrainz ve Last.fm scrobble (Last.fm için kendi API anahtarınızı girersiniz); Windows medya denetimleri ve görev çubuğu düğmeleri; gizli oturum; kurulum sürümünde imzalı otomatik güncelleme.

## Telefon ve bilgisayar

Flowy for Android, aynı çaların telefondaki hâlidir. Kütüphanenizin evi bilgisayardır; eşleşmiş telefon tam bir kopya tutar ve kütüphaneyi doğrudan düzenler. Hiçbir şey bir Flowy sunucusundan geçmez.

- **QR kodla eşleşme.** Bilgisayarda Ayarlar > Cihazlar bölümünü açın, paylaşımı açın ve "Cihaz ekle"yi seçin. 2 dakika sonra geçersiz olan bir QR kod ve eşleşme metni görünür. Kodu telefondan okutun (kamera izni yalnız tarayıcı açılırken istenir) ve isteği bilgisayarda onaylayın. Siz onaylamadan hiçbir şey paylaşılmaz; "Erişimi kaldır" bir cihazı anında keser.
- **Tek ortak hesap.** Bilgisayardaki kütüphane değişiklikleri (beğeniler, listeler, paylaşılan klasörler) birkaç saniye içinde telefona ulaşır. Telefonda şarkı beğenip beğeniyi kaldırabilir, çalma listesi oluşturabilir, yeniden adlandırabilir, silebilir, sıralayabilir; şarkı ekleyip çıkarabilirsiniz. Bilgisayara ulaşılamazken yaptığınız değişiklikler bir kuyrukta bekler ve sırayla gönderilir. Her cihaza düzenleme ve çalma yönetimi izni ayrı ayrı verilir ya da verilmez.
- **İsterseniz tek dinleme geçmişi.** Ayarlar > Cihazlar'da bir cihaz için açın; geçmiş, istatistikler, notlar ve engellenen sanatçılar ortak olsun. Varsayılan olarak kapalıdır; geçmişi bir cihazda temizlerseniz öteki silmeden önce sorar.
- **Bilgisayardaki müziği telefonda çalın.** Bilgisayardan akıtın ya da çevrimdışı dinlemek için indirin. Sık çaldığınız şarkılar, belirlediğiniz boyut sınırı içinde otomatik de indirilebilir.
- **Uzaktan yönetim ve devir.** Telefon bilgisayarda çalmayı başlatıp duraklatabilir, şarkı atlatabilir, konum ve ses düzeyini ayarlayabilir. "Bu cihazda devam et", geçerli kuyruğu ve konumu eşleşmiş bir cihaza her iki yönde devreder.
- **Telefona göre yapıldı.** Alt sayfa menüleri, aşağı çekince içinde arama açılan ve yerinde düzenlenen çalma listeleri, şarkı değiştirmek için kaydırma, hız, perde ve döngü denetimleri, kilit ekranı ve bildirim denetimleri, ana ekran widget'ı, uyku zamanlayıcısı, görsel olarak kaydedip paylaşabileceğiniz söz kartları ve Android Auto'da gezinme (önce Flowy'yi telefonda bir kez açın).
- **Gizli.** Bağlantılar sabitlenmiş TLS, cihaz başına belirteç ve yalnız özel ağ adresleri kullanır. Gizli oturum diğer cihazla hiçbir şey paylaşmaz.

<sub>Arayüz telefonunuzun diline uyar. Bilinen sınırlar için [sık sorulan sorulara](#sık-sorulan-sorular) bakın.</sub>

<details>
<summary><b>Özelliklerin tam listesi</b></summary>

- **Arama ve gezinme:** YouTube Music'te şarkı ve video arama; sanatçı, albüm ve çalma listesi sayfaları. Sanatçı sayfası son çıkanı ve içinde arama, süzme ve sıralama yapılan tam diskografiyi gösterir. Sonuçlar dinlediklerinize göre sıralanır; kitaplığınızdaki şarkılar bağlantı yokken de hemen görünür. Sıralama cihazınızda yapılır, Ayarlar'dan kapatılabilir.
- **Kişiselleştirilmiş ana sayfa:** ana sayfa dinleme geçmişinize göre şekillenebilir. Kendi eşleşmiş telefonunuzla paylaşmayı seçmezseniz geçmiş bilgisayarınızda kalır. İsterseniz genel listelere geçebilir ya da görmek istemediğiniz sanatçıları gizleyebilirsiniz.
- **Oynatma:** şimdi çalıyor ekranı, LRCLIB'den şarkı sözleri ve Japonca, Korece, Çince satırların Latin harfli okunuşu, yeniden sıralanabilir çalma sırası, şarkılar arası geçiş (crossfade), ses düzeyini eşitleme, sessizliği atlama, ses efektleri (lo-fi, eko, yankı gibi), şarkıya özel hız ve perde, uyku zamanlayıcısı.
- **10 bantlı ekolayzır:** hazır ayarlar ve ön yükselticiyle.
- **Akıllı karıştırma:** önerilen şarkıları sıraya katar; normal karıştırma da yakın zamanda çalınanları ve art arda aynı sanatçıyı geriye iter.
- **İndirme ve çevrimdışı dinleme:** şarkıları isteyerek indirin, kaliteyi seçin, bağlantı olmadan dinleyin.
- **Akor ve enstrüman paneli:** akor ve ton sesten yerelde tanınır (ağ kullanılmaz); gitar, ukulele ve piyano diyagramları, transpoze ve kapo.
- **Kütüphane:** beğenilen şarkılar, yerel çalma listeleri, filtreleme ve sıralama, yinelenenleri bulma; hızlı arama paleti (Ctrl+K).
- **Kendi müziğiniz:** Ayarlar > Kitaplık > Yerel dosyalar'dan klasör ekleyin; Flowy MP3, FLAC, M4A, OGG Vorbis, Opus ve WAV dosyalarını etiketleri ve kapaklarıyla, YouTube Music şarkılarıyla karışık çalar. Dosyalar yalnız okunur, kopyalanmaz ya da yüklenmez.
- **Akıllı çalma listeleri:** son 30 günün favorileri, unutulmuş beğeniler ve yeni keşifler; hepsi bilgisayarınızda hesaplanır.
- **Arkadaşa liste gönderme:** isteğe bağlı bir ayar "Arkadaşa gönder"i ekler; şarkı adları ve YouTube Music bağlantılarından oluşan küçük bir `.flowy-share` dosyası kaydeder, ses ya da hesap verisi içermez.
- **Müzik dışı bölümleri atlama:** isteğe bağlı SponsorBlock ayarı müzik videolarındaki konuşma ve giriş bölümlerini atlar.
- **Yılın özeti:** İstatistikler sayfası dinleme yılınızın "Yılın özeti" hikâyesini bilgisayarda ve telefonda, en çok dinlediğiniz şarkının kapağı ve dalga biçimiyle oynatır. Yılınızı, haftanızı, ayınızı, en çok dinlediklerinizi ya da tek bir şarkıyı da kart yapıp kaydedebilir, bilgisayarda kopyalayabilir, telefonda paylaşabilirsiniz.
- **Ayar ve liste dosyaları:** Ayarlar > Gelişmiş, tercihlerinizi (puan, not ve etiketlerinizle) JSON dosyası olarak dışa ve içe aktarır; bir çalma listesinin menüsü onu M3U8 ya da JSON olarak dışa aktarır.
- **Telefon ve bilgisayar:** ev ağınız üzerinden QR eşleşme, tek ortak kütüphane, uzaktan yönetim, devir ve otomatik indirme ([Telefon ve bilgisayar](#telefon-ve-bilgisayar)).
- **Arayüz dilleri:** Türkçe, İngilizce, İspanyolca, Almanca, Portekizce (Brezilya), Fransızca, Rusça ve Japonca; sistem dilinden otomatik seçilir ya da Ayarlar'dan (Dil) değiştirilir.
- **Aktarma:** Spotify ve YouTube çalma listelerini bağlantı yapıştırarak aktarın (Kütüphane → Liste aktar). Spotify'ın hesapsız yolu bir listenin en fazla ilk 100 şarkısını verir; listenin tamamını Spotify'dan kopyalayarak aktarabilirsiniz. "Dosyadan aktar" Exportify CSV, Apple Music / iTunes kitaplık XML'i, M3U/M3U8, metin listelerini (her satır "Sanatçı - Şarkı", sıra fark etmez, yapıştırılabilir) ve Spotify veri arşivini okur; dosyalar yalnız cihazınızda okunur, yarım kalan aktarma sürdürülebilir. Giriş yaparak YouTube Music profilinizi de (beğenilenler ve çalma listeleri) aktarabilirsiniz.
- **Bağlantılar:** Discord Rich Presence, ListenBrainz ve Last.fm scrobble (Last.fm için kendi API anahtarınızı girersiniz). Discord bağlandıktan sonra ayrı bir ayar, arkadaşların oturumunuza Discord'dan katılmasına izin verir.
- **Sanatçı istatistikleri:** sanatçı sayfalarında herkese açık veriler (MusicBrainz eşleşmesiyle Spotify aylık dinleyici) ve isteğe bağlı Flowy aylık dinlenme sayısı. Kendi dinleme istatistikleriniz bilgisayarınızda hesaplanır.
- **Oyun modu:** bir oyun çalışırken Flowy en az kaynakla çalışır, müzik sürer.
- **Performans ön ayarları:** Pil dostu, Dengeli ve Akıcı; ayrıca görsel efektleri kapatan hafif mod.
- **Temalar:** bilgisayarda ve telefonda Klasik, Plakçı, Sinema, Hi-Fi, Flowfy, Flowtube ve Simsiyah ([Temalar](#temalar)).
- **Görünüm:** özel başlık çubuğu, kapaktan vurgu rengi, Mica ya da Acrylic saydamlık; OpenGL açılamayan bilgisayarlarda yazılımla çizim.
- **Mini oynatıcı (Windows):** hep üstte duran, üç boyda küçük bir pencere. Renklerini kapaktan alır; o anki söz satırını, beğeni, ses ve şarkı konumu denetimlerini gösterir. Oyun modunda da çalışır.
- **Söz kartları:** en çok beş satır seçin; kapak, kapağın renkleri ve şarkının dalga biçimiyle bir görsele dönüşsün. Görünümü ve boyu (gönderi ya da hikâye) seçin; bilgisayarda kaydedin ya da kopyalayın, telefonda kaydedin ya da paylaşın.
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

### Windows

Son sürüm [GitHub Sürümler sayfasında](https://github.com/alperensu/flowy/releases/latest). Windows, Android ve Linux dosyaları aynı sürüm sayfasında. Windows için şu iki dosyadan birini seçin:

- **`Flowy_<sürüm>_x64-setup.exe` (önerilen):** Kurulum dosyası. Yönetici izni istemez, yalnız sizin kullanıcınıza `%LOCALAPPDATA%\Flowy` altına kurar. Başlat menüsüne ve masaüstüne kısayol ekler, "Uygulamalar ve özellikler" bölümünden kaldırılabilir.
- **`Flowy_<sürüm>_x64-portable.zip`:** Taşınabilir sürüm. Zip'i bir klasöre açıp `Flowy.exe` dosyasını çalıştırın. Yeni sürüm çıktığında kendini güncellemez; yeni zip'i elle indirmeniz gerekir.

Windows 10 veya 11 (64 bit) gerekir.

### Android

Android uygulaması Google Play'de değildir. İmzalı APK'yı Windows dosyalarının bulunduğu GitHub sürüm sayfasından indirin. Hemen her telefon için `arm64-v8a` dosyasını kullanın; `x86_64` emülatörler ve x86 cihazlar içindir. Android 8.0 ya da daha yenisi gerekir; Android, kullandığınız tarayıcıdan ya da dosya yöneticisinden uygulama kurmaya izin vermenizi isteyecektir. SHA-256 özetlerini aynı sayfadaki `SHA256SUMS.txt` dosyasında bulabilirsiniz.

Uygulama güncellemeleri kendisi denetleyebilir ve onayı sistemin yükleyicisine bırakır.

### Linux (deneme)

Aynı sürüm sayfasından `Flowy-<sürüm>-x86_64.AppImage` dosyasını indirin, çalıştırılabilir yapıp açın:

```bash
chmod +x Flowy-<sürüm>-x86_64.AppImage
./Flowy-<sürüm>-x86_64.AppImage
```

Ubuntu 22.04 kadar güncel ya da daha yeni, 64 bit (x86_64) bir sistem gerekir. KDE Plasma ve GNOME'da, yalnız sanal makinede denendi. Medya tuşları, tepsi simgesi ve mini oynatıcı var. Genel kısayollar, oyun modu ve yapay zekâ asistanı bağlantısı şimdilik yalnız Windows'ta; YouTube Music girişi tarayıcıya yazılan bir kodla yapılır. Yeni sürüm çıkınca Flowy haber verir ve sürüm sayfasını açar; Linux'ta kendini güncellemez.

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
| `Ctrl` + `L` | Arama kutusuna odaklan |
| `Ctrl` + `F` | Kitaplığı filtrele |
| `F1` / `Ctrl` + `/` | Kısayolları aç veya kapat |
| `Alt` + `←` / `→` | Önceki / sonraki sayfa (fare geri ve ileri tuşları da çalışır) |
| `Alt` + `Home` | Ana sayfaya git |
| `Ctrl` + `Shift` + `L` | Beğenilenleri aç |
| `Ctrl` + `N` | Yeni çalma listesi |
| `Esc` | Açık menüyü veya pencereyi kapat |
| `Boşluk` | Çal / duraklat |
| `Enter` | Odaktaki düğmeyi çalıştır, satırı çal |
| `Ctrl` + `→` / `←` | Sonraki / önceki şarkı |
| `Ctrl` + `↑` / `↓` | Sesi artır / azalt |
| `Shift` + `→` / `←` | 5 sn ileri / geri sar |
| `M` | Sesi kapat / aç |
| `Ctrl` + `S` | Karıştırma kipini döndür (Kapalı, Karıştır, Akıllı) |
| `Ctrl` + `R` | Tekrar kipini döndür |
| `Ctrl` + `D` | Çalan şarkıyı beğen ya da beğeniyi kaldır |
| `,` / `.` | Çalma hızını azalt / artır |
| `A` / `B` / `L` | Döngü başlangıcı / sonu / döngüyü kapat |
| `↑` / `↓` | Hızlı arama sonuçlarında gezin |
| `Menü` / `Shift` + `F10` | Odaktaki öğenin menüsünü aç |
| `Alt` + `↑` / `↓` | Odaktaki çalma sırası öğesini taşı |
| `Delete` / `Backspace` | Odaktaki çalma sırası öğesini kaldır |
| `Ctrl` + `A` | Çalma sırasında ya da bir çalma listesinde tümünü seç |

</details>

## Gizlilik

- Verileriniz için Flowy'nin kendi sunucusu yok, hesap gerekmez. Analiz ya da izleme yok: müzik istekleri dışında bilgisayarınızdan çıkan her şey isteğe bağlıdır, anonim bir dinlenme sayacı ve çökme raporları; ikisi de siz evet demeden kapalıdır.
- Dinleme geçmişi, kütüphane ve ayarlar yalnız bilgisayarınızda tutulur: veritabanı `%APPDATA%\Flowy`, önbellekler `%LOCALAPPDATA%\Flowy` altında.
- **Otomatik listeler** varsayılan olarak açıktır. Radyoda olduğu gibi YouTube Music'e yalnız seçilen tohum şarkı ve sanatçı kimlikleri, yeni çıkanlar için de albüm kimlikleri gider; dinleme geçmişiniz, dinlenme sayıları, saatler ve ruh hali etiketleri gitmez. YouTube, IP adresi ve ziyaretçi kimliği gibi olağan bağlantı bilgilerini görür. Arka plan turu günde en çok bir kez çalışır; çevrimdışıyken, ölçülü bağlantıda ve oyun modunda bekler. Otomatik listeler ayarını kapatınca listeler gizlenir ve yenileme durur.
- Telefonla paylaşım siz açıp bir cihazı onaylayana kadar kapalıdır. Yalnız yerel ağınızda çalışır; kütüphane verisi bir Flowy sunucusuna gitmez.
- Dinleme geçmişini Ayarlar > Gizlilik bölümünden silebilirsiniz; uygulamayı kaldırmak veri klasörlerine dokunmaz.

<details>
<summary><b>Gizlilik notlarının tamamı: kim kiminle konuşuyor</b></summary>

<br>

- Uygulama arama ve çalma için YouTube Music'e, şarkı sözleri için LRCLIB'e bağlanır. Kulaklık listesini indirdiğinizde ya da yenilediğinizde OPRA profil listesini opra.roonlabs.net adresinden indirir; seçtiğiniz model gönderilmez. Bu hizmetler kendi gizlilik koşullarına tabidir. Sanatçı sayfaları, istatistikleri göstermek için MusicBrainz'e ve Spotify'ın herkese açık sayfalarına da bağlanabilir.
- **YouTube girişi isteğe bağlıdır.** "YouTube Music ile giriş", Google'ın kendi sayfasını yalnız Google ve YouTube giriş sayfalarını https ile açan ayrı bir pencerede (Microsoft Edge WebView2) gösterir. Flowy parolanızı görmez, sayfayı okumaz. Yalnız YouTube oturum çerezlerinizi Windows kimlik bilgisi deposunda saklar ve çıkış yapınca siler; pencerenin geçici tarayıcı profili pencere kapanınca silinir. Bu pencerede Chromium'un cihaza bağlı oturum özelliği kapalıdır, çünkü o anahtar geçici profille birlikte kaybolurdu. Kodla giriş de kullanılabilir.
- Flowy, YouTube Music isteklerinin ülke ve dil ayarını Windows'taki ülke/bölge seçimine göre belirler. Bölge okunamazsa Türkiye varsayılanı kullanılır.
- Yeni sürüm denetimi için GitHub'a (api.github.com ve sürüm dosyaları) bağlanır; Ayarlar > Güncellemeler bölümünden otomatik güncelleme kapatılabilir. Çalma listesi aktarırken verdiğiniz Spotify/YouTube bağlantısı ilgili hizmete gönderilir.
- **İsteğe bağlı dinlenme sayacı:** Flowy sanatçı başına dinlenme sayabilir. Varsayılan olarak kapalıdır ve bir kez sorulur. Kabul ederseniz küçük bir Cloudflare Worker'a ([`services/sayac`](services/sayac)) yalnız sanatçının YouTube kanal kimliği ve isteğe bağlı olarak şarkının YouTube video kimliği gönderilir. Kullanıcı aracısı ve hesap saklanmaz. IP adresiniz hız sınırı için kullanılır, sayaç veritabanına yazılmaz. Gizli oturumda hiçbir şey gönderilmez. Ayarlar'dan istediğiniz an kapatabilirsiniz.
- **Çökme ve donma raporları:** Ayarlar > Gizlilik'te üç durumlu bir seçenek var: Sor (varsayılan), Her zaman ve Asla. Rapor uygulama sürümünü, Windows sürümünü, hata iletisini ve son günlük satırlarını içerir. Klasörleriniz ve hesap bilgileriniz gönderilmez; bellek dökümleri bilgisayarınızda kalır.
- **Telefon ve bilgisayar:** eşleşmiş bir cihaz yalnız paylaşmayı seçtiğiniz klasörleri, çalma listelerini ve (izin verirseniz) beğenileri, ayrıca gizli oturumda değilseniz çalan şarkıyı alır. Dinleme geçmişi, istatistikler, notlar ve engellenen sanatçılar yalnız o cihaz için ayrıca açarsanız iki yönde eşitlenir; bu izin varsayılan olarak kapalıdır. Bağlantılar sabitlenmiş sertifikayla şifrelenir, cihaz başına belirteç kullanır ve yalnız özel ağ adreslerini kabul eder. Flowy güvenlik duvarı kuralı eklemez.
- **İsteğe bağlı SponsorBlock:** açarsanız, müzik dışı bölümleri sorgulamak için çalan şarkının kimliğinin kısa bir özeti SponsorBlock'a gönderilir.
- **Discord üzerinden isteğe bağlı birlikte dinleme:** Discord'u bağlayıp Ayarlar > Bağlantılar'dan izin verirseniz, çalan şarkı ve konum dinlenme sayacıyla aynı Worker üzerinden iletilir.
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
<summary><b>Arayüz hangi dilleri destekliyor?</b></summary>

<br>

Türkçe, İngilizce, İspanyolca, Almanca, Portekizce (Brezilya), Fransızca, Rusça ve Japonca. Flowy sistem dilinize göre birini seçer, bulamazsa İngilizceye döner; Ayarlar'dan (Dil) değiştirebilirsiniz. Bu sürümde sekiz dilin çevirisi de tamdır. Dilinizde yanlış duran bir satır görürseniz düzeltmenizi bekleriz. Çeviri katalogları `crates/flowy-app/lang` altındadır; bir dili düzeltmek ya da eklemek için [CONTRIBUTING.md](CONTRIBUTING.md) dosyasına bakın.

</details>

<details>
<summary><b>macOS, Linux ya da iPhone'da çalışır mı?</b></summary>

<br>

Linux için bir deneme sürümü var (bkz. [Kurulum](#kurulum)). macOS ve iPhone sürümü yok. Flowy ayrıca Windows 10 ve 11'de (64 bit) ve Android 8.0 ya da daha yenisinde çalışır.

</details>

<details>
<summary><b>Telefon ile bilgisayarın eşitlenmesi için internet ya da hesap gerekir mi?</b></summary>

<br>

Hesap da Flowy sunucusu da yok. Doğrudan yerel ağınız üzerinden eşitlenirler; bu yüzden değişikliklerin aktarılması için ikisinin aynı ağda (örneğin aynı Wi-Fi'da) olması gerekir. Telefon bilgisayar olmadan da çalışır: son kopyayı gösterir ve çevrimdışı indirmelerinizi çalar; değişiklikler bilgisayara yeniden ulaşılana kadar bekler. YouTube Music'ten akıtmak yine internet ister.

</details>

<details id="bilinen-sınırlar">
<summary><b>Bilinen sınırlar neler?</b></summary>

<br>

- Cihazlar arası paylaşım yalnız aynı yerel ağda çalışır.
- Telefonu eşleştirmeden ya da 0.5.6'dan önce telefonda yaptığınız beğeniler, bir kez taşıyınca bilgisayara ulaşır (Ayarlar > Cihazlar > "Kitaplığı hesaba taşı"). Taşınan bir şarkının beğenisini sonradan bilgisayarda kaldırırsanız telefonda beğenili kalır.
- Android uygulaması Google Play'den değil, GitHub'dan kurulur.
- Telefon ve bilgisayar özellikleri otomatik testlerle ve Android emülatöründe denendi; gerçek telefonlarda henüz çok sınanmadı, Android Auto da gerçek bir araçta denenmedi.
- Dinleme geçmişini paylaşmak için telefonda ve bilgisayarda 0.6.1 ya da daha yeni sürüm gerekir.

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

Bunlar planlanan işlerdir. Hiçbiri henüz yayımlanmadı; tarih yok, sıra da söz değildir.

- [ ] **Aynı ağda birlikte dinleme:** evdeki birkaç cihazda aynı şarkıyı eşzamanlı çalın.
- [ ] **Masaüstünden Chromecast:** çalmayı bir Chromecast'e gönderin.
- [ ] **Tek adımda yedekleme ve geri yükleme:** tüm kütüphanenizi ve ayarlarınızı kaydedip geri getirin. Bugün ayarları dışa ve içe aktarabilir, bir çalma listesini dosya olarak dışa aktarabilirsiniz (tam özellik listesine bakın).
- [ ] **Günlük miksler:** dinlediklerinizden oluşan kişisel miksler.
- [ ] **Uyandırma alarmı:** seçtiğiniz saatte bir çalma listesi başlatın.
- [ ] **Liste başına karıştırma kipi:** her çalma listesi, albüm, sanatçı sayfası ve arama kendi Kapalı, Karıştır ya da Akıllı ayarını hatırlar.

Fikirler ve oylar [issues](https://github.com/alperensu/flowy/issues) sayfasında memnuniyetle karşılanır.

## Kaynaktan derleme

Gerekenler: Rust (kararlı sürüm, MSVC araç zinciri) ve Visual Studio Build Tools (C++ iş yükü). Android uygulaması `android/` klasöründen Gradle ve Android NDK ile derlenir.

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

Hata bildirimleri, fikirler ve çekme istekleri (pull request) memnuniyetle karşılanır. **Çeviriler de memnuniyetle karşılanır**: hem bu README dosyaları hem de uygulama arayüzü için (eksik metinleri `python scripts/i18n-extract.py --stats` gösterir). Derleme, test ve değişiklik gönderme adımları için [CONTRIBUTING.md](CONTRIBUTING.md) dosyasına bakın (İngilizce). CI şunları çalıştırır: `cargo fmt --all --check`, `cargo clippy --workspace --all-targets -- -D warnings` ve `cargo test --workspace`.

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
