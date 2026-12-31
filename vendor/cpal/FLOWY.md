# cpal 0.18.2

crates.io paketinin kaynak kodu, manifesti, README ve lisansı (Apache-2.0); örnekler çıkarıldı.
Paket SHA-256 değeri `6f02e8d0327b42d3e2e4ab2119af397344eb9fc54a34bf0ddeaa1277af8681f1`.

## Android'de uzun tamponlu çıkış

cpal'da AAudio başarım kipini seçecek bir ayar yok; çıkış genel karıştırıcıdan açılıyordu.
Telefonun ses efekti (Dolby ve benzeri) tek bir çıkışa bağlanır ve o an çalan en öncelikli
müzik çıkışına taşınır: başka bir uygulama uzun tamponlu bir oynatıcı açınca Flowy'nin tonu
değişebilir. Çıkış artık `PowerSaving` kipinde istenir; müzik uygulamalarının kullandığı yol,
pili de daha az harcar. Cihaz desteklemezse AAudio kendiliğinden eski yola döner.

Değişen dosya: `src/host/aaudio/mod.rs` (`build_output_stream`). Sürüm yükseltilirken taşınmalı.
