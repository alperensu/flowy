# RustyPipe 0.11.4

crates.io paketinin kaynak kodu, manifesti, README ve lisansı. Paket SHA-256 değeri
`3bf8d7c42ac7860a078f63f90d6513dd3833585337e65b5fca9f74ddba2d59ef`.

## Yanıt gövdesi sınırı

`raw` hazır metin döndürür; istemci oluşturucusu yanıt gövdesini araya girip sınırlayamaz.
Değerlendirilen yollar:

- Dışarıdan istemci ayarı vermek: `build_with_client` yalnız reqwest `ClientBuilder` alır;
  onda yanıt gövdesini sınırlayan bir ayar ya da ara katman yok.
- `raw` çağrılarını kendi istemcimizle yapmak: oturum başlıklarını ve istek gövdesini
  yeniden üretmek gerekir; rustypipe'ın kendi içindeki okumalar yine sınırsız kalır.
- Paketi yamalamak (seçilen, en küçük yol): gövde okuma noktaları `src/lib.rs` içindeki
  `read_text` / `read_json` işlevlerine yönlendirildi.

Açılmış gövde 8 MiB ile sınırlıdır; baştaki UTF-8 BOM atılır. Değişen dosyalar: `src/lib.rs`, `src/client/mod.rs`,
`src/deobfuscate.rs`, `src/util/visitor_data.rs`. Sürüm yükseltilirken bu yama taşınmalı.

## Yerel kimlik temizliği

`user_auth_forget`: çıkışta, eski örneğin kopyalarındaki belirteç ve çerez sunucu iptalinden
bağımsız olarak bellekten düşürülür.
