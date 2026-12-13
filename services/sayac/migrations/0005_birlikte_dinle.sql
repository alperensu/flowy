-- Birlikte dinle: kısa ömürlü oturum. (0004 numarası oyun-cokme dalındaki 0004_cokme.sql içindir.)
-- `okuma`: bir konuğun durumu en son ne zaman okuduğu (ms). Ev sahibi "dinleyen var mı" bilgisini
-- bundan öğrenir; dinleyen yokken yayın seyrek yapılır.
CREATE TABLE dinleme_oturumu (
  id TEXT PRIMARY KEY,
  anahtar TEXT NOT NULL,
  sarki TEXT,
  konum INTEGER NOT NULL,
  caliyor INTEGER NOT NULL,
  zaman INTEGER NOT NULL,
  bitis INTEGER NOT NULL,
  okuma INTEGER NOT NULL DEFAULT 0
) WITHOUT ROWID;

CREATE INDEX dinleme_oturumu_bitis ON dinleme_oturumu (bitis);
