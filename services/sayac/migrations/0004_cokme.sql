-- Uygulamanın kullanıcı onayıyla gönderdiği çökme ve donma raporları. IP ya da kullanıcı
-- aracısı saklanmaz; istemci kullanıcı klasörünü ve gizli değerleri göndermeden önce maskeler.
CREATE TABLE IF NOT EXISTS cokme (
  id        INTEGER PRIMARY KEY AUTOINCREMENT,
  surum     TEXT NOT NULL,
  os        TEXT NOT NULL,
  tur       TEXT NOT NULL CHECK (tur IN ('cokme', 'donma')),
  ilk_satir TEXT NOT NULL,           -- iletinin ilk satırı (gruplama ve Discord özeti)
  ileti     TEXT NOT NULL,
  yigin     TEXT NOT NULL DEFAULT '',
  gunluk    TEXT NOT NULL DEFAULT '',
  tarih     TEXT NOT NULL            -- UTC ISO 8601
);
CREATE INDEX IF NOT EXISTS cokme_tarih ON cokme(tarih);
CREATE INDEX IF NOT EXISTS cokme_grup ON cokme(surum, tur, ilk_satir);
