CREATE TABLE dinleme_oturumu (
  id TEXT PRIMARY KEY,
  anahtar TEXT NOT NULL,
  sarki TEXT,
  konum INTEGER NOT NULL,
  caliyor INTEGER NOT NULL,
  zaman INTEGER NOT NULL,
  bitis INTEGER NOT NULL
) WITHOUT ROWID;

CREATE INDEX dinleme_oturumu_bitis ON dinleme_oturumu (bitis);
