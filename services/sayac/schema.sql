-- Flowy dinlenme sayacı (D1 veritabanı: flowy-sayac). Yalnız sanatçı kimliği ve ay başına toplam.
-- Kullanıcı, IP, cihaz ya da şarkı bilgisi saklanmaz.
CREATE TABLE IF NOT EXISTS dinleme (
  sanatci  TEXT NOT NULL,            -- YouTube kanal kimliği (UC + 22 karakter)
  ay       TEXT NOT NULL,            -- sunucu saatiyle UTC, YYYY-MM
  adet     INTEGER NOT NULL DEFAULT 0,
  gun      TEXT NOT NULL DEFAULT '', -- son artışın günü (UTC, YYYY-MM-DD)
  gun_adet INTEGER NOT NULL DEFAULT 0, -- o günkü artış sayısı (günlük sınır için)
  PRIMARY KEY (sanatci, ay)
) WITHOUT ROWID;

-- Uygulama içi geri bildirim: puan (1-5), isteğe bağlı metin ve sürüm. IP ya da kullanıcı
-- aracısı saklanmaz.
CREATE TABLE IF NOT EXISTS geri_bildirim (
  id    INTEGER PRIMARY KEY AUTOINCREMENT,
  puan  INTEGER NOT NULL CHECK (puan BETWEEN 1 AND 5),
  metin TEXT NOT NULL DEFAULT '',
  surum TEXT NOT NULL,
  tarih TEXT NOT NULL              -- UTC ISO 8601
);
CREATE INDEX IF NOT EXISTS geri_bildirim_tarih ON geri_bildirim(tarih);

-- Şarkı başına (YouTube video kimliği) tüm zamanlar toplamı ve güncel ayın adedi; tek satır.
CREATE TABLE IF NOT EXISTS sarki_dinleme (
  sarki    TEXT PRIMARY KEY,         -- YouTube video kimliği (11 karakter)
  toplam   INTEGER NOT NULL DEFAULT 0,
  ay       TEXT NOT NULL,            -- ay_adet'in ait olduğu ay (UTC, YYYY-MM)
  ay_adet  INTEGER NOT NULL DEFAULT 0,
  gun      TEXT NOT NULL DEFAULT '', -- son artışın günü (UTC)
  gun_adet INTEGER NOT NULL DEFAULT 0
) WITHOUT ROWID;
