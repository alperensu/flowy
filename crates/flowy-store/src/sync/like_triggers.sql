-- Beğenilerin yakalanması. Tetikleyiciler veritabanında kalır ve 0.5.11 ikilisinin içinde de
-- çalışır: yalnız SQLite'ın yerleşik fonksiyonları. Dışarıdaki INSERT OR IGNORE gövdedeki
-- OR REPLACE'i geçersiz kılar, bu yüzden açık UPSERT. Gövde değişirse ad `sync2_` olur.
CREATE TRIGGER IF NOT EXISTS sync1_like_insert AFTER INSERT ON liked
WHEN EXISTS (SELECT 1 FROM sync_self WHERE id = 1 AND coalesce(applying, 0) = 0)
BEGIN
    INSERT INTO sync_record (kind, key, stamp, origin, deleted, seq, shared, from_computer, held,
                             edit)
    SELECT 'like', NEW.provider || ':' || NEW.id,
           CAST(strftime('%s', 'now') AS INTEGER)
               + CAST(coalesce(clock_offset_ms, 0) AS INTEGER) / 1000,
           coalesce(device_uid, ''), 0, coalesce(CAST(next_seq AS INTEGER), 1), 0, 0, NULL,
           coalesce(CAST(next_seq AS INTEGER), 1)
    FROM sync_self WHERE id = 1
    ON CONFLICT (kind, key) DO UPDATE SET
        stamp = max(excluded.stamp, coalesce(CAST(sync_record.stamp AS INTEGER), 0) + 1),
        origin = excluded.origin, deleted = excluded.deleted, seq = excluded.seq,
        shared = 0, from_computer = 0, held = NULL, by_peer = NULL, edit = excluded.edit;
    UPDATE sync_self SET next_seq = coalesce(CAST(next_seq AS INTEGER), 1) + 1 WHERE id = 1;
END;
CREATE TRIGGER IF NOT EXISTS sync1_like_delete AFTER DELETE ON liked
WHEN EXISTS (SELECT 1 FROM sync_self WHERE id = 1 AND coalesce(applying, 0) = 0)
BEGIN
    INSERT INTO sync_record (kind, key, stamp, origin, deleted, seq, shared, from_computer, held,
                             edit)
    SELECT 'like', OLD.provider || ':' || OLD.id,
           CAST(strftime('%s', 'now') AS INTEGER)
               + CAST(coalesce(clock_offset_ms, 0) AS INTEGER) / 1000,
           coalesce(device_uid, ''), 1, coalesce(CAST(next_seq AS INTEGER), 1), 0, 0, NULL,
           coalesce(CAST(next_seq AS INTEGER), 1)
    FROM sync_self WHERE id = 1
    ON CONFLICT (kind, key) DO UPDATE SET
        stamp = max(excluded.stamp, coalesce(CAST(sync_record.stamp AS INTEGER), 0) + 1),
        origin = excluded.origin, deleted = excluded.deleted, seq = excluded.seq,
        shared = 0, from_computer = 0, held = NULL, by_peer = NULL, edit = excluded.edit;
    UPDATE sync_self SET next_seq = coalesce(CAST(next_seq AS INTEGER), 1) + 1 WHERE id = 1;
END;
