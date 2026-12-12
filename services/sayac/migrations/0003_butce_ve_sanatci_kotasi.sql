-- Küresel günlük yazım bütçesi ve saatlik Discord iletim sayacı: tek koşullu artışla harcanır.
CREATE TABLE IF NOT EXISTS butce (
  anahtar TEXT PRIMARY KEY,          -- 'yazim:YYYY-MM-DD' ya da 'discord:YYYY-MM-DDTHH'
  adet    INTEGER NOT NULL,
  gun     TEXT NOT NULL              -- cron budaması için UTC günü
) WITHOUT ROWID;

-- UTC günü başına ilk kez eklenen (sanatçı, ay) satırı sayısı.
CREATE TABLE IF NOT EXISTS yeni_sanatci_gunluk (
  gun  TEXT PRIMARY KEY,
  adet INTEGER NOT NULL
) WITHOUT ROWID;

CREATE TRIGGER IF NOT EXISTS yeni_sanatci_say AFTER INSERT ON dinleme
BEGIN
  INSERT INTO yeni_sanatci_gunluk (gun, adet) VALUES (NEW.gun, 1)
  ON CONFLICT(gun) DO UPDATE SET adet = adet + 1;
END;

-- Haftalık cron'un `WHERE ay < ?` budaması tam tarama yapmasın.
CREATE INDEX IF NOT EXISTS dinleme_ay ON dinleme(ay);
