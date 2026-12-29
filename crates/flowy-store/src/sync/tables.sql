-- Ortak hesabın kayıt eşitlemesi. Tablolar yalnız eklenir; `user_version` değişmez.
-- Sütunlarda NOT NULL / UNIQUE yoktur (birincil anahtar dışında): tetikleyiciler kullanıcının
-- kendi yazma işleminin içinde çalışır ve bozuk bir eşitleme satırı o yazmayı düşürmemelidir.
CREATE TABLE IF NOT EXISTS sync_self (
    id INTEGER PRIMARY KEY CHECK (id = 1),
    device_uid TEXT,
    next_seq INTEGER,
    clock_offset_ms INTEGER,
    applying INTEGER,
    next_batch INTEGER
);
-- Değer canlı tablodan okunur; `held`: bu cihazda gösterilemeyen değer. `shared`: bu sürüm bir
-- eşte var (ondan geldi ya da o kabul etti). `from_computer`: telefonda, bu şarkı yalnız
-- bilgisayardan geldi (otomatik indirme kotası bunu sorar). `known`: bu kaydın bir eşte olduğu bilinen
-- en büyük damgası; `sent`: gönderilip yanıtı gelmemiş en büyük damga (eş almış olabilir). Tetikleyiciler
-- ikisine de dokunmaz, saat düzeltmesi onların altına inmez. `by_peer`: burada hiç
-- olmamış bir şarkının bu eşten gelen kaydı (mezar taşı ya da `held`); eş başına kotayı bu sayar.
-- `own`: `held` olmadan önce burada gerçek bir kaydı vardı, silinince yabancı sayılmaz. `edit`: içeriğin
-- son değiştiği andaki `seq`. Yeniden gönderme ve saat düzeltmesi ona dokunmaz: "soru açıldığından beri
-- değişti mi" bununla sorulur.
CREATE TABLE IF NOT EXISTS sync_record (
    kind TEXT, key TEXT, stamp INTEGER, origin TEXT, deleted INTEGER, seq INTEGER,
    shared INTEGER, from_computer INTEGER, held TEXT, known INTEGER, sent INTEGER,
    by_peer TEXT, own INTEGER, edit INTEGER,
    PRIMARY KEY (kind, key)
) WITHOUT ROWID;
CREATE INDEX IF NOT EXISTS sync_record_seq ON sync_record (seq);
CREATE INDEX IF NOT EXISTS sync_record_private ON sync_record (kind, key) WHERE held = '-';
CREATE INDEX IF NOT EXISTS sync_record_stamp ON sync_record (stamp);
CREATE INDEX IF NOT EXISTS sync_record_by_peer ON sync_record (by_peer) WHERE by_peer IS NOT NULL;
-- Bir eşle nerede kalındığı. `peer`: telefonda ev bilgisayarının kimliği (`lan_hosts.host_id`),
-- bilgisayarda eşleşmiş cihazın kimliği (`lan_devices.device_id`). `merged`: bu ev kayıt modunda.
-- `acked_seq`: telefonda, bilgisayarın aldığını söylediği yer (`pushed_seq` ondan ileri olabilir:
-- bilgisayardan gelen kayıtlar geri gönderilmez). `full`: beğeni sınırı dolduğu için eşitlenmeyen var;
-- `full_at`: sınırı aşan bu cihazınkiyse, ilk reddedildiği andaki `seq` (sonra bir silme olursa baştan okunur).
CREATE TABLE IF NOT EXISTS sync_peer (
    peer TEXT PRIMARY KEY, pushed_seq INTEGER, acked_seq INTEGER, pulled_seq INTEGER, gen TEXT,
    merged INTEGER, scope TEXT, last_ok INTEGER, warning TEXT,
    full INTEGER, full_at INTEGER
);
-- Uygulanmadan bekleyenler (neden: `PEND_*`, sync/mod.rs). `seq`: beklemeye alınırken buradaki kaydın
-- `edit`i; `batch`: kullanıcıya gösterilen kümenin kimliği (yanıt onu taşır).
CREATE TABLE IF NOT EXISTS sync_pending (
    peer TEXT NOT NULL, reason TEXT NOT NULL, kind TEXT NOT NULL, key TEXT NOT NULL,
    seq INTEGER, stamp INTEGER, record_json TEXT, at INTEGER, batch INTEGER,
    PRIMARY KEY (peer, reason, kind, key)
) WITHOUT ROWID;
CREATE INDEX IF NOT EXISTS sync_pending_brake ON sync_pending (kind, key) WHERE reason = 'brake';
-- Bir eşin sildikleri, geri alınabilsin diye 30 gün. `edit`: silmenin kimliği (kayıt bu arada
-- değiştiyse geri alınmaz). `asked`: kullanıcı onayladı, frene sayılmaz.
CREATE TABLE IF NOT EXISTS sync_overwritten (
    id INTEGER PRIMARY KEY AUTOINCREMENT, at INTEGER, peer TEXT, kind TEXT, key TEXT,
    value_json TEXT, edit INTEGER, asked INTEGER
);
CREATE INDEX IF NOT EXISTS sync_overwritten_key ON sync_overwritten (kind, key);
