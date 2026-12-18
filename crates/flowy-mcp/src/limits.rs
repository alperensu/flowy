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
pub const IDS_MAX: usize = 25;
/// Bağlantı kurulduktan sonra anahtarın gelmesi için süre (saniye).
pub const HELLO_TIMEOUT_SECS: u64 = 1;
/// Bir aracın çalışması için süre (saniye).
pub const CALL_TIMEOUT_SECS: u64 = 30;
/// Hiç istek gelmeyen bağlantı bu kadar sonra kapatılır (saniye); köprü yeniden bağlanır.
pub const IDLE_TIMEOUT_SECS: u64 = 30 * 60;
/// Anahtarın (ilk iletinin) en büyük boyutu.
pub const HELLO_MAX_BYTES: usize = 1024;
/// Anahtarını henüz doğrulamamış bağlantılar için ayrı (küçük) sınır.
pub const MAX_UNAUTH_CONNECTIONS: usize = 4;
/// Tüm bağlantılar toplamı: saniyede en çok istek.
pub const GLOBAL_REQUESTS_PER_SECOND: usize = 60;
/// Bu kadar bozuk/sınır aşan satırdan sonra bağlantı kapatılır.
pub const MAX_BAD_LINES: usize = 10;
pub const MAX_RATE_STRIKES: usize = 100;
/// Değiştiren çağrılar: bağlantı başına dakikada.
pub const MUTATIONS_PER_MINUTE_CONN: usize = 60;
/// Kitaplık düzenlemeleri (liste/beğeni): tüm bağlantılar toplamı, dakikada.
pub const LIBRARY_EDITS_PER_MINUTE: usize = 30;
/// Listeden çıkarılan şarkı sayısı, dakikada.
pub const REMOVALS_PER_MINUTE: usize = 50;
/// Listeye eklenen şarkı sayısı (ağ istekleri dahil), dakikada.
pub const ADDS_PER_MINUTE: usize = 100;
/// Yeni oluşturulan çalma listesi, dakikada.
pub const CREATES_PER_MINUTE: usize = 5;
/// Tek çağrıda ses düzeyi en çok bu kadar değişir (ani yükselmeye karşı).
pub const MAX_VOLUME_STEP: u8 = 40;
/// Köprünün Flowy yanıtını bekleme süresi (saniye); sunucunun çağrı süresinden biraz uzun.
pub const CLIENT_READ_TIMEOUT_SECS: u64 = 35;
/// Boru ileti sürümü (`hello.v`).
pub const WIRE_VERSION: u32 = 1;
