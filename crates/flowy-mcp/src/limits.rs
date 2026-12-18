//! Tüm sınırlar tek yerde (hem köprü hem Flowy aynı değerleri kullanır).

/// Bir iletinin (satırın) en büyük boyutu: 256 KiB.
pub const MAX_MESSAGE_BYTES: usize = 256 * 1024;
/// Köprünün Flowy'den kabul ettiği en büyük yanıt satırı.
pub const MAX_REPLY_BYTES: usize = 4 * 1024 * 1024;
/// Bağlantı başına saniyede en çok istek.
pub const MAX_REQUESTS_PER_SECOND: usize = 20;
/// Aynı anda en çok bağlantı.
pub const MAX_CONNECTIONS: usize = 4;
/// Çalma listesi adı vb. adlar (karakter).
pub const NAME_MAX_CHARS: usize = 100;
/// Arama sorgusu (karakter).
pub const QUERY_MAX_CHARS: usize = 200;
/// Liste sonuçlarının varsayılan ve üst sınırı.
pub const LIST_DEFAULT: usize = 50;
pub const LIST_MAX: usize = 200;
/// Tek çağrıda işlenen en çok şarkı kimliği (listeye ekleme/çıkarma).
pub const IDS_MAX: usize = 50;
/// Bağlantı kurulduktan sonra anahtarın gelmesi için süre (saniye).
pub const HELLO_TIMEOUT_SECS: u64 = 5;
/// Bir aracın çalışması için süre (saniye).
pub const CALL_TIMEOUT_SECS: u64 = 30;
/// Hiç istek gelmeyen bağlantı bu kadar sonra kapatılır (saniye); köprü yeniden bağlanır.
pub const IDLE_TIMEOUT_SECS: u64 = 30 * 60;
/// Anahtarın (ilk iletinin) en büyük boyutu.
pub const HELLO_MAX_BYTES: usize = 1024;
