-- Birlikte dinle: oturum yaşam süresi (acilis), konuk anahtarı özeti (konuk) ve oturum günlük yazım kotası
-- (gun, gun_yazim). Mevcut satırlar için acilis = zaman: eski oturumlar son yazımdan itibaren 6 saat yaşar.
ALTER TABLE dinleme_oturumu ADD COLUMN konuk TEXT NOT NULL DEFAULT '';
ALTER TABLE dinleme_oturumu ADD COLUMN acilis INTEGER NOT NULL DEFAULT 0;
ALTER TABLE dinleme_oturumu ADD COLUMN gun TEXT NOT NULL DEFAULT '';
ALTER TABLE dinleme_oturumu ADD COLUMN gun_yazim INTEGER NOT NULL DEFAULT 0;
UPDATE dinleme_oturumu SET acilis = zaman WHERE acilis = 0;
