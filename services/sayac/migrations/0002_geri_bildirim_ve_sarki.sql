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
CREATE INDEX IF NOT EXISTS sarki_dinleme_ay ON sarki_dinleme(ay);

-- UTC günü başına ilk kez eklenen şarkı satırı sayısı.
CREATE TABLE IF NOT EXISTS yeni_sarki_gunluk (
  gun  TEXT PRIMARY KEY,
  adet INTEGER NOT NULL
) WITHOUT ROWID;

CREATE TRIGGER IF NOT EXISTS yeni_sarki_say AFTER INSERT ON sarki_dinleme
BEGIN
  INSERT INTO yeni_sarki_gunluk (gun, adet) VALUES (NEW.gun, 1)
  ON CONFLICT(gun) DO UPDATE SET adet = adet + 1;
END;
