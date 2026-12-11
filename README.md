# Flowy

Flowy, Rust ve Slint ile yazılan açık kaynaklı bir masaüstü müzik çalardır. Müzik kaynağı olarak YouTube Music kullanır.

**Durum:** Faz 1 geliştiriliyor.

## Derleme

```
cargo build --workspace
cargo test --workspace
```

## Geliştirme

- Uygulamayı çalıştırmak: `cargo run -p flowy-app --release`
- `FLOWY_DATA_DIR=<klasör>`: veritabanı (`flowy.db`) ve önbellekler (`images/`, `ytmusic/`) bu klasörde tutulur. Belirtilmezse veritabanı `%APPDATA%\Flowy`, önbellekler `%LOCALAPPDATA%\Flowy` altındadır. Elle ve demo denemelerinde gerçek kullanıcı verisine dokunmamak için geçici bir klasör verin.
- `--demo-play "sorgu"`: arar ve ilk sonuçları kısık seste (≤ %15) çalar; ölçüm ve ekran görüntüsü içindir.
- `--demo-route <sayfa>`: açılışta bir sayfaya gider (`home`, `search:<sorgu>`, `library`, `artist:<kimlik>`, `album:<kimlik>`, `playlist:<kimlik|liked|local:N>`, `now`, `settings`, `queue`, `palette[:<sorgu>]`); `docs/design/shots/` ekran görüntüleri içindir.
- `--software-fallback`: OpenGL başlatılamadığında uygulamanın kendini yeniden başlattığı bayrak. Yazılım çizimiyle açılır ve geri düşüş bildirimini gösterir. Kalıcı `ui.gl_failed` bayrağını bu bayrak değil, yalnız gerçek OpenGL başlatma hatası yazar; Ayarlar > Görünüm'deki "OpenGL'i yeniden dene" bayrağı siler.

## Lisans

GPL-3.0-or-later — ayrıntılar için [LICENSE](LICENSE) dosyasına bakın.
