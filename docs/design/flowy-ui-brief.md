# Flowy arayüz brief'i (Faz 1, Task 7)

Bu belge Flowy v2 arayüzünün görsel dilini sabitler. Arayüz kodu (`crates/flowy-app/ui/**`) buna uyar; değişiklik önce burada yapılır.

## 1. His

Sakin, karanlık bir oda; ışığın tek kaynağı çalan şarkının kapağı. Arayüz kendini göstermez, müziği çerçeveler. "Hafif cam": her şey camdan değil, yalnızca yüzen iki-üç panel camdır. Hareket hızlı başlar, yumuşak durur (ease-out), hiçbir şey zıplamaz.

Üç kelime: **sessiz, derin, kapak-renkli**.

## 2. Referanslar

Bu referanslar bu oturumda canlı olarak açılıp ekran görüntüsüyle incelenmedi. `cider.sh` sayfası yalnızca metin olarak okundu (tam ekran kapak, kapak tonlu ekranlar vurgusu). Diğerleri bilgiden tarif edilmiştir.

| Referans | Aldığımız | Almadığımız |
|---|---|---|
| Apple Music (macOS, Sonoma+) | Kenar çubuğunun yarı saydam malzemesi, ince 1 px açık kenarlıklar, büyük kapak + sade tipografi, kapak renginden türeyen zemin | Kırmızı marka rengi, kalabalık üst araç çubuğu |
| Cider | Kapaktan türeyen bulanık tam pencere zemini, kapak tonlu arayüz | Yoğun gradyan "aura" efektleri, çok sayıda yüzen rozet |
| Arc Browser | Pencere kenarından içeri çekilmiş **yüzen paneller** (her yanda boşluk), büyük köşe yarıçapı, sade aktif-öğe göstergesi | Renkli tema gradyanları, oyuncaklı ikonlar |

## 3. Yasak klişeler (görürsen düzelt)

- Mor-pembe neon gradyan; her yerde gradyan. Gradyan yalnız kapaktan türeyen zeminde var.
- Emoji ikonlar. Tüm ikonlar Lucide SVG (`crates/flowy-app/ui/icons/`, ISC lisansı aynı klasörde).
- Her karta gölge + glow. Gölge yalnızca üzerine gelinen kartta ve yüzen panellerde, hafif.
- Inter / Segoe dışı rastgele font karışımı. Tek aile.
- Spotify yeşili (ton 125–155°, doygun). Kapak yeşilse vurgu doygunluğu düşürülür (bkz. §6).
- "Good evening" / "İyi akşamlar" tarzı selamlama kopyası. Başlıklar işlevseldir: "Ana sayfa", "Ara", "Kütüphane".
- "Yakında" ekranı, sahte düğme. Çalışmayan düğme gösterilmez veya devre dışı görünür.
- Tam opak beyaz metin bloğu üstüne beyaz glow, cam üstünde cam üstünde cam (en fazla bir katman blur).

## 4. Tipografi

- Aile: **Segoe UI Variable** (Windows 11 sistem fontu, paketlenmez). Başlıklar `Segoe UI Variable Display`, gövde `Segoe UI Variable Text`. Türkçe karakterler (ş ğ İ ı ç ö ü) ekran görüntüsünde kontrol edilir.
- Ölçek (px): **12** (süre, ikincil etiket) / **13** (gövde, liste) / **15** (çalar başlığı, vurgulu gövde) / **20** (bölüm başlığı) / **28** (sayfa alt başlığı) / **40** (sayfa başlığı).
- Ağırlık: 400 gövde, 600 başlık ve vurgulu satır. 700+ kullanılmaz.
- Metin renkleri: birincil `#F2F1EE` (saf beyaz değil, sıcak), ikincil `#F2F1EE` %62, üçüncül %40.

## 5. Boşluk ve biçim

- Boşluk ölçeği: **4 / 8 / 12 / 16 / 24 / 32**. Tek istisna: başlık ile alt satır arasındaki 2 px metin aralığı.
- Pencere içi kenar boşluğu (yüzen paneller): 12.
- Köşe yarıçapı: panel 16, kart 12, gezinme/liste satırı 8–10, kapak 8 (küçük) / 12 (büyük), düğme tam yuvarlak.
- Kenar çubuğu 232 px; pencere genişliği 1100 px altında 68 px ikon rayına daralır (240 ms).
- Çalar çubuğu 80 px yükseklik, tam genişlikte yüzen panel. 1000 px altında ses kaydırıcısı gizlenir, yalnız ses ikonu kalır.

## 6. Renk

- Zemin: `#0E0F13` (mürekkep). Kapak yoksa bunun üstünde çok hafif ılık bir ton.
- Yüzeyler beyazın alfa katmanları: cam dolgu yukarıdan aşağı `#FFFFFF` %9 → %4 ile %3 arası degrade (saydamlık kapalıyken düz `#1A1B21` %92), saç teli kenarlık `#FFFFFF` %12, üst kenarda köşelerden içeride 1 px iç parıltı (`#FFFFFF` %22, uçlarda söner), üzerine gelme `#FFFFFF` %6, basılı/aktif `#FFFFFF` %10.
- **Vurgu kapaktan türetilir** (`images::accent_from_rgba`): ağırlıklı ortalama ton (gri piksellerin ağırlığı düşük), sonra okunabilirlik kıskacı: HSL açıklık 0.68–0.74, doygunluk en fazla 0.55; ton 125–155° ise doygunluk en fazla 0.30 (Spotify yeşili değil). Kapak yoksa varsayılan vurgu kehribar `#E6B980`.
- Vurgu az kullanılır: ilerleme dolgusu, aktif gezinme göstergesi, beğen kalbi, açık karıştır/tekrar ikonu. Oynat düğmesi vurgu değil, açık zemin + koyu ikon.
- Zemin görüntüsü: `ImageCache::blurred_background` (Rust'ta bir kez bulanıklaştırılmış), ardından `images::normalize_background`: ortalama parlaklık 0.15'e ölçeklenir (koyu kapaklar en çok 3 kat aydınlatılır), ton korunur, doygunluk ×1.3. Üstünde `#0E0F13` %35 (üst) → %60 → %80 (alt) örtü. Açık kapakta da oda karanlık kalır, renkli kapakta oda o renge boyanır. Vurgu renginde zayıf ortam ışığı kapak varken de %60 güçte kalır. Kapak değişince 400 ms çapraz geçiş; geçiş sürerken gelen kapak, geçiş bitince uygulanır.

## 7. Hareket

- Süreler: `anim-fast` 160 ms (üzerine gelme, basma), `anim-med` 240 ms (sayfa geçişi, panel daralma), `anim-slow` 350 ms (kapak/vurgu geçişi). Zemin 400 ms.
- Eğri: `cubic-bezier(0.2, 0.8, 0.2, 1)` her yerde.
- Sayfa geçişi: yeni sayfa 24 px aşağıdan yukarı kayarak + solarak gelir (240 ms); eski sayfa yerinde 160 ms'de söner.
- Basma: ikon ve oynat düğmeleri 0.92, metinli düğmeler 0.96 ölçeğe iner; oynat düğmesi üzerine gelince 1.04, kart kapağı 1.03.
- Aktif gezinme göstergesi (3 px vurgu çubuğu) etkin öğede 0→16 px büyüyerek belirir.
- Toast alttan 16 px kayarak gelir, 3 sn kalır.

## 8. İkonlar

Lucide 0.560.0 (`lucide-static`), çizgi kalınlığı 1.75'e indirildi (sakin görünüm). `*-fill.svg` dosyaları aynı ikonların dolgulu türevleri (oynat, duraklat, kalp, önceki, sonraki). Boyut: 16 (liste), 18 (çalar ikincil), 20 (gezinme), oynat düğmesinde 18 dolgulu. Renk Slint `colorize` ile.

## 9. Kontrol listesi (ekran görüntüsü incelemesinde)

1. 1440×900 ve 900×700'de hiçbir metin taşmıyor, kesilen metin üç nokta ile bitiyor.
2. Vurgu rengi koyu zeminde okunuyor, yeşile kaymıyor.
3. Ekranda aynı anda en fazla üç blur alanı: kenar çubuğu, çalar çubuğu ve açıksa kuyruk çekmecesi (toast opak, blur yok).
4. Türkçe karakterler doğru.
5. Yasak klişelerden hiçbiri yok.
