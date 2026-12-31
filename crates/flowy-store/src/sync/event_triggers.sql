-- Dinleme olaylarının yakalanması (`plays`, `listen_events`). `like_triggers.sql` ile aynı kurallar:
-- 0.5.11 ikilisinin içinde de çalışır, hiçbir değer kullanıcının yazmasını düşüremez. `added` son
-- temizlemenin çizgisinden her zaman büyüktür: temizledikten sonra eklenen bir olay (eski tarihli bir
-- içe aktarma da) o temizlemeyle silinmez. Silinen satırın kaydı da gider; bu bir silme bildirimi
-- değildir (budama da silmedir), bildirimi `remove_play` ve temizleme yazar.
CREATE TRIGGER IF NOT EXISTS sync1_plays_insert AFTER INSERT ON plays
WHEN EXISTS (SELECT 1 FROM sync_self WHERE id = 1 AND coalesce(applying, 0) = 0)
BEGIN
    INSERT INTO sync_event (stream, local_id, added, deleted)
    SELECT 'plays', NEW.seq,
           max(CAST(strftime('%s', 'now') AS INTEGER)
                   + CAST(coalesce(clock_offset_ms, 0) AS INTEGER) / 1000,
               coalesce((SELECT CAST(mark AS INTEGER) FROM sync_clear WHERE stream = 'plays'), 0)
                   + 1),
           0
    FROM sync_self WHERE id = 1;
END;
CREATE TRIGGER IF NOT EXISTS sync1_plays_delete AFTER DELETE ON plays
BEGIN
    DELETE FROM sync_event WHERE stream = 'plays' AND local_id = OLD.seq;
END;
CREATE TRIGGER IF NOT EXISTS sync1_listens_insert AFTER INSERT ON listen_events
WHEN EXISTS (SELECT 1 FROM sync_self WHERE id = 1 AND coalesce(applying, 0) = 0)
BEGIN
    INSERT INTO sync_event (stream, local_id, added, deleted)
    SELECT 'listens', NEW.id,
           max(CAST(strftime('%s', 'now') AS INTEGER)
                   + CAST(coalesce(clock_offset_ms, 0) AS INTEGER) / 1000,
               coalesce((SELECT CAST(mark AS INTEGER) FROM sync_clear WHERE stream = 'listens'), 0)
                   + 1),
           0
    FROM sync_self WHERE id = 1;
END;
CREATE TRIGGER IF NOT EXISTS sync1_listens_delete AFTER DELETE ON listen_events
BEGIN
    DELETE FROM sync_event WHERE stream = 'listens' AND local_id = OLD.id;
END;
