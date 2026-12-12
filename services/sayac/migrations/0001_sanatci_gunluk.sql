-- İlk kurulum ve üç sütunlu eski D1 şeması için ortak başlangıç.
CREATE TABLE IF NOT EXISTS dinleme (
  sanatci TEXT NOT NULL,
  ay      TEXT NOT NULL,
  adet    INTEGER NOT NULL DEFAULT 0,
  PRIMARY KEY (sanatci, ay)
) WITHOUT ROWID;

-- Wrangler bu sürümü d1_migrations tablosuna kaydeder ve ALTER'ları bir kez uygular.
ALTER TABLE dinleme ADD COLUMN gun TEXT NOT NULL DEFAULT '';
ALTER TABLE dinleme ADD COLUMN gun_adet INTEGER NOT NULL DEFAULT 0;
