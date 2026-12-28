# RustyPipe 0.11.4

crates.io paketinin kaynak kodu, manifesti, README ve lisans?. Paket SHA-256 de?eri
`3bf8d7c42ac7860a078f63f90d6513dd3833585337e65b5fca9f74ddba2d59ef`.

`raw` haz?r metin d?nd?r?r. ?stemci olu?turucusu yan?t g?vdesini araya girip
s?n?rlayamaz. Oturum ba?l?klar?n? ve istekleri tekrar ?retmeden okuma s?ras?nda
s?n?r koymak i?in `src/lib.rs` i?indeki `read_text` kullan?l?r. Metin yan?tlar?
a??ld?ktan sonra 8 MiB ile s?n?rl?d?r. De?i?iklik `client/mod.rs`, `deobfuscate.rs`
ve `util/visitor_data.rs` i?indeki okuma noktalar?n? kapsar.
