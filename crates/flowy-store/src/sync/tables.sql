-- Ortak hesabın kayıt eşitlemesi. Tablolar yalnız eklenir; `user_version` değişmez.
-- Sütunlarda NOT NULL / UNIQUE yoktur (birincil anahtar dışında): tetikleyiciler kullanıcının
-- kendi yazma işleminin içinde çalışır ve bozuk bir eşitleme satırı o yazmayı düşürmemelidir.
CREATE TABLE IF NOT EXISTS sync_self (
    id INTEGER PRIMARY KEY CHECK (id = 1),
    device_uid TEXT,
    next_seq INTEGER,
    clock_offset_ms INTEGER,
    applying INTEGER
);
-- Değer canlı tablodan okunur; `held`: bu cihazda gösterilemeyen değer. `shared`: bu sürüm bir
-- eşte var (ondan geldi ya da o kabul etti). `from_computer`: telefonda, bu şarkı yalnız
-- bilgisayardan geldi (otomatik indirme kotası bunu sorar).
CREATE TABLE IF NOT EXISTS sync_record (
    kind TEXT, key TEXT, stamp INTEGER, origin TEXT, deleted INTEGER, seq INTEGER,
    shared INTEGER, from_computer INTEGER, held TEXT,
    PRIMARY KEY (kind, key)
) WITHOUT ROWID;
CREATE INDEX IF NOT EXISTS sync_record_seq ON sync_record (seq);
CREATE INDEX IF NOT EXISTS sync_record_private ON sync_record (kind, key) WHERE held = '-';
-- Bir eşle nerede kalındığı. `peer`: telefonda ev bilgisayarının kimliği (`lan_hosts.host_id`),
-- bilgisayarda eşleşmiş cihazın kimliği (`lan_devices.device_id`). `merged`: bu ev kayıt modunda.
-- `acked_seq`: telefonda, bilgisayarın aldığını söylediği yer (`pushed_seq` ondan ileri olabilir:
-- bilgisayardan gelen kayıtlar geri gönderilmez).
CREATE TABLE IF NOT EXISTS sync_peer (
    peer TEXT PRIMARY KEY, pushed_seq INTEGER, acked_seq INTEGER, pulled_seq INTEGER, gen TEXT,
    merged INTEGER, scope TEXT, last_ok INTEGER, warning TEXT
);
-- Uygulanmadan bekleyenler (neden: `PEND_*`, sync/mod.rs).
CREATE TABLE IF NOT EXISTS sync_pending (
    peer TEXT NOT NULL, reason TEXT NOT NULL, kind TEXT NOT NULL, key TEXT NOT NULL,
    seq INTEGER, stamp INTEGER, record_json TEXT, at INTEGER,
    PRIMARY KEY (peer, reason, kind, key)
) WITHOUT ROWID;
-- Bir eşin sildikleri, geri alınabilsin diye 30 gün.
CREATE TABLE IF NOT EXISTS sync_overwritten (
    id INTEGER PRIMARY KEY AUTOINCREMENT, at INTEGER, peer TEXT, kind TEXT, key TEXT,
    value_json TEXT
);
