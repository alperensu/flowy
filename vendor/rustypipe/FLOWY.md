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
`src/cache.rs`, `src/error.rs`,
`src/deobfuscate.rs`, `src/util/visitor_data.rs`. Sürüm yükseltilirken bu yama taşınmalı.

## Biten oturum

`CacheStorage::session_ended` `true` dönünce istemci ve bütün kopyaları belirteci ve çerezi
kullanmaz (`RustyPipe::live`), süren yenilemenin getirdiği belirteç de atılır (`keep_token`).
Yalnız `user_auth_logout` (sunucu iptali) kimliği okumaya devam eder; bunun için `keep_token`
bitmiş oturumda eldeki belirteci silmez. `user_auth_access_token_with` yenileme,
`user_auth_logout_with` iptal isteğini testte dışarıdan alır.

`http_request` kimlik taşıyan bir isteği oturum bittikten sonra yeniden göndermez
(`http_request_retrying` yalnız test içindir). API çağrılarının denemeleri her seferinde isteği
`live()` üzerinden yeniden kurar.

## Kod yoklaması

`user_auth_login` hata gövdesini durum kodundan bağımsız okur ve `slow_down` yanıtını
`AuthError::SlowDown` olarak bildirir. Aralığı ve iptali Flowy yönetir (`auth.rs`, `poll_code`).
