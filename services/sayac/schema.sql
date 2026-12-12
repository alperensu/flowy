-- Flowy dinlenme sayacı (D1 veritabanı: flowy-sayac). Yalnız sanatçı kimliği ve ay başına toplam.
-- Kullanıcı, IP, cihaz ya da şarkı bilgisi saklanmaz.
CREATE TABLE IF NOT EXISTS dinleme (
  sanatci TEXT NOT NULL,            -- YouTube kanal kimliği (UC + 22 karakter)
  ay      TEXT NOT NULL,            -- sunucu saatiyle UTC, YYYY-MM
  adet    INTEGER NOT NULL DEFAULT 0,
  PRIMARY KEY (sanatci, ay)
) WITHOUT ROWID;
