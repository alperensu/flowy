//! Çevrimdışı scrobble kuyruğu (ListenBrainz / Last.fm). Kayıtlar kalıcıdır; gönderim
//! başarısız olursa deneme sayısı ve sonraki deneme zamanı güncellenir (geri çekilme).

use rusqlite::params;

use crate::Store;

/// Kuyrukta tutulan en çok bekleyen kayıt (sağlayıcı başına değil, toplam). Aşılırsa en
/// eski kayıtlar silinir.
pub const SCROBBLE_QUEUE_CAP: usize = 10_000;

/// Kuyruktaki bir kayıt. `payload` sağlayıcıdan bağımsız JSON'dur (çağıran çözer).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct QueuedScrobble {
    pub id: i64,
    pub provider: String,
    pub payload: String,
    pub listened_at: i64,
    pub attempts: u32,
}

impl Store {
    /// Kayıt ekler; üst sınır aşılırsa en eski kayıtları siler. Silinen sayısını döndürür.
    pub fn scrobble_enqueue(
        &self,
        provider: &str,
        account: &str,
        payload: &str,
        listened_at: i64,
    ) -> anyhow::Result<usize> {
        let now = self.now();
        let mut conn = self.conn();
        let tx = conn.transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)?;
        tx.execute(
            "INSERT INTO scrobble_queue (provider, account, payload, listened_at, created_at)
             VALUES (?1, ?2, ?3, ?4, ?5)",
            params![provider, account, payload, listened_at, now],
        )?;
        let dropped = tx.execute(
            "DELETE FROM scrobble_queue WHERE id IN (
                 SELECT id FROM scrobble_queue ORDER BY listened_at ASC, id ASC
                 LIMIT max(0, (SELECT count(*) FROM scrobble_queue) - ?1))",
            params![SCROBBLE_QUEUE_CAP as i64],
        )?;
        tx.commit()?;
        Ok(dropped)
    }

    /// Zamanı gelmiş kayıtlar (en eski dinleme önce), en çok `limit` tane. Yalnızca
    /// verilen hesabın kayıtları döner.
    pub fn scrobble_due(
        &self,
        provider: &str,
        account: &str,
        now: i64,
        limit: usize,
    ) -> anyhow::Result<Vec<QueuedScrobble>> {
        let conn = self.conn();
        let mut st = conn.prepare(
            "SELECT id, provider, payload, listened_at, attempts FROM scrobble_queue
             WHERE provider = ?1 AND account = ?4 AND next_attempt_at <= ?2
             ORDER BY listened_at ASC, id ASC LIMIT ?3",
        )?;
        let rows = st.query_map(params![provider, now, limit as i64, account], |r| {
            Ok(QueuedScrobble {
                id: r.get(0)?,
                provider: r.get(1)?,
                payload: r.get(2)?,
                listened_at: r.get(3)?,
                attempts: r.get::<_, i64>(4)?.max(0) as u32,
            })
        })?;
        Ok(rows.collect::<Result<_, _>>()?)
    }

    /// Gönderilen (veya kalıcı olarak reddedilen) kayıtları siler.
    pub fn scrobble_delete(&self, ids: &[i64]) -> anyhow::Result<()> {
        let mut conn = self.conn();
        let tx = conn.transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)?;
        for id in ids {
            tx.execute("DELETE FROM scrobble_queue WHERE id = ?1", params![id])?;
        }
        tx.commit()?;
        Ok(())
    }

    /// Başarısız denemeyi kaydeder: deneme sayısını artırır, sonraki denemeyi erteler.
    pub fn scrobble_mark_failed(&self, ids: &[i64], next_attempt_at: i64) -> anyhow::Result<()> {
        let mut conn = self.conn();
        let tx = conn.transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)?;
        for id in ids {
            tx.execute(
                "UPDATE scrobble_queue SET attempts = attempts + 1, next_attempt_at = ?2
                 WHERE id = ?1",
                params![id, next_attempt_at],
            )?;
        }
        tx.commit()?;
        Ok(())
    }

    /// Önceki hesaba ait kayıtları siler (hesap değişti): yalnızca `keep_account` kalır.
    pub fn scrobble_drop_other_accounts(
        &self,
        provider: &str,
        keep_account: &str,
    ) -> anyhow::Result<usize> {
        Ok(self.conn().execute(
            "DELETE FROM scrobble_queue WHERE provider = ?1 AND account <> ?2",
            params![provider, keep_account],
        )?)
    }

    /// Sağlayıcının bu HESABA ait tüm bekleyen kayıtlarını `until` anına kadar erteler
    /// (deneme sayısı artmaz): sağlayıcıya ulaşılamıyorsa kalan kayıtlar da beklesin. Başka
    /// hesabın satırlarına dokunmaz (gecikmiş bir yanıt yeni hesabı ertelemesin).
    pub fn scrobble_defer_provider(
        &self,
        provider: &str,
        account: &str,
        until: i64,
    ) -> anyhow::Result<()> {
        self.conn().execute(
            "UPDATE scrobble_queue SET next_attempt_at = ?3
             WHERE provider = ?1 AND account = ?2 AND next_attempt_at < ?3",
            params![provider, account, until],
        )?;
        Ok(())
    }

    /// Hesabın satırlarındaki ertelemeyi kaldırır (hesap değişince başka hesabın
    /// ertelemesi taşınmasın).
    pub fn scrobble_clear_deferral(&self, provider: &str, account: &str) -> anyhow::Result<()> {
        self.conn().execute(
            "UPDATE scrobble_queue SET next_attempt_at = 0
             WHERE provider = ?1 AND account = ?2 AND next_attempt_at > 0",
            params![provider, account],
        )?;
        Ok(())
    }

    /// Sağlayıcının bekleyen kayıt sayısı (zamanı gelmemiş olanlar dahil).
    pub fn scrobble_pending(&self, provider: &str) -> usize {
        self.conn()
            .query_row(
                "SELECT count(*) FROM scrobble_queue WHERE provider = ?1",
                params![provider],
                |r| r.get::<_, i64>(0),
            )
            .map(|n| n.max(0) as usize)
            .unwrap_or(0)
    }

    /// Sağlayıcının tüm bekleyen kayıtlarını siler (hesap bağlantısı kesilince).
    pub fn scrobble_clear(&self, provider: &str) -> anyhow::Result<()> {
        self.conn().execute(
            "DELETE FROM scrobble_queue WHERE provider = ?1",
            params![provider],
        )?;
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn persists_across_reopen_and_orders_by_listen_time() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("q.db");
        {
            let s = Store::open(&path).unwrap();
            s.scrobble_enqueue("lb", "", "{\"b\":1}", 200).unwrap();
            s.scrobble_enqueue("lb", "", "{\"a\":1}", 100).unwrap();
            s.scrobble_enqueue("lastfm", "", "{}", 50).unwrap();
        }
        let s = Store::open(&path).unwrap();
        let due = s.scrobble_due("lb", "", 1_000, 10).unwrap();
        assert_eq!(due.len(), 2);
        assert_eq!(due[0].listened_at, 100);
        assert_eq!(s.scrobble_pending("lastfm"), 1);
    }

    #[test]
    fn failure_defers_and_counts_attempts() {
        let s = Store::open_in_memory().unwrap();
        s.scrobble_enqueue("lb", "", "{}", 10).unwrap();
        let id = s.scrobble_due("lb", "", 0, 5).unwrap()[0].id;
        s.scrobble_enqueue("lb", "", "{}", 11).unwrap();
        s.scrobble_mark_failed(&[id], 500).unwrap();
        s.scrobble_defer_provider("lb", "", 500).unwrap();
        assert!(s.scrobble_due("lb", "", 499, 5).unwrap().is_empty());
        let due = s.scrobble_due("lb", "", 500, 5).unwrap();
        assert_eq!(due[0].attempts, 1);
        assert_eq!(due.len(), 2);
        assert_eq!(due[1].attempts, 0);
        s.scrobble_delete(&[id]).unwrap();
        assert_eq!(s.scrobble_pending("lb"), 1);
    }

    #[test]
    fn rows_are_segregated_per_account() {
        let s = Store::open_in_memory().unwrap();
        s.scrobble_enqueue("lb", "A", "{}", 1).unwrap();
        s.scrobble_enqueue("lb", "B", "{}", 2).unwrap();
        assert_eq!(s.scrobble_due("lb", "B", 10, 10).unwrap().len(), 1);
        assert_eq!(s.scrobble_drop_other_accounts("lb", "B").unwrap(), 1);
        assert_eq!(s.scrobble_pending("lb"), 1);
        assert!(s.scrobble_due("lb", "A", 10, 10).unwrap().is_empty());
    }

    #[test]
    fn cap_drops_oldest() {
        let s = Store::open_in_memory().unwrap();
        for i in 0..SCROBBLE_QUEUE_CAP as i64 {
            s.scrobble_enqueue("lb", "", "{}", i).unwrap();
        }
        let dropped = s
            .scrobble_enqueue("lb", "", "{}", SCROBBLE_QUEUE_CAP as i64)
            .unwrap();
        assert_eq!(dropped, 1);
        assert_eq!(s.scrobble_pending("lb"), SCROBBLE_QUEUE_CAP);
        assert_eq!(s.scrobble_due("lb", "", 0, 1).unwrap()[0].listened_at, 1);
    }

    #[test]
    fn reopen_gives_an_independent_connection_to_the_same_file() {
        let dir = tempfile::tempdir().unwrap();
        let s = Store::open(&dir.path().join("f.db")).unwrap();
        let other = s.reopen().expect("dosya veritabanı yeniden açılmalı");
        assert!(!std::sync::Arc::ptr_eq(&s.conn, &other.conn));
        s.scrobble_enqueue("lb", "a", "{}", 1).unwrap();
        assert_eq!(other.scrobble_due("lb", "a", 10, 5).unwrap().len(), 1);
        assert!(Store::open_in_memory().unwrap().reopen().is_none());
    }

    #[test]
    fn deferral_is_scoped_to_the_account() {
        let s = Store::open_in_memory().unwrap();
        s.scrobble_enqueue("lb", "a", "{}", 1).unwrap();
        s.scrobble_enqueue("lb", "b", "{}", 2).unwrap();
        s.scrobble_defer_provider("lb", "a", 500).unwrap();
        assert!(s.scrobble_due("lb", "a", 10, 5).unwrap().is_empty());
        assert_eq!(s.scrobble_due("lb", "b", 10, 5).unwrap().len(), 1);
        s.scrobble_clear_deferral("lb", "a").unwrap();
        assert_eq!(s.scrobble_due("lb", "a", 10, 5).unwrap().len(), 1);
    }

    #[test]
    fn read_then_write_transaction_survives_a_second_connection() {
        // A deferred transaction that reads, then sees another connection commit, fails to
        // upgrade with SQLITE_BUSY_SNAPSHOT; IMMEDIATE takes the write lock up front.
        let dir = tempfile::tempdir().unwrap();
        let s = Store::open(&dir.path().join("f.db")).unwrap();
        let other = s.reopen().unwrap();
        s.scrobble_enqueue("lb", "a", "{}", 1).unwrap();
        let (go_tx, go_rx) = std::sync::mpsc::channel::<()>();
        let (done_tx, done_rx) = std::sync::mpsc::channel::<()>();
        let h = std::thread::spawn(move || {
            go_rx.recv().unwrap();
            // Writer on the second connection waits (busy_timeout) until the first commits.
            other.scrobble_enqueue("lb", "a", "{}", 2).unwrap();
            done_tx.send(()).unwrap();
        });
        {
            let mut conn = s.conn();
            let tx = conn
                .transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)
                .unwrap();
            let n: i64 = tx
                .query_row("SELECT count(*) FROM scrobble_queue", [], |r| r.get(0))
                .unwrap();
            go_tx.send(()).unwrap();
            std::thread::sleep(std::time::Duration::from_millis(100));
            assert!(
                done_rx.try_recv().is_err(),
                "ikinci bağlantı kilidi beklemedi"
            );
            tx.execute(
                "INSERT INTO scrobble_queue (provider, account, payload, listened_at, created_at)
                 VALUES ('lb', 'a', '{}', ?1, 0)",
                rusqlite::params![10 + n],
            )
            .unwrap();
            tx.commit().unwrap();
        }
        h.join().unwrap();
        assert_eq!(s.scrobble_pending("lb"), 3);
    }
}
