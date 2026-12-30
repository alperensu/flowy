//! İki ve üç cihaz arasında kayıt eşitlemesi. Her ileti gerçek JSON gövdesinden geçer.

use std::collections::BTreeMap;

use flowy_plugin_api::Track;

use super::*;
use crate::{LanHostRecord, LibraryOp, LocalTrackRecord, OpEnv, OpTrack, OpsRequest, RawOp, Store};

mod events;
mod regress;

const HOST: &str = "11111111-1111-4111-8111-111111111111";
const FILE: &str = "aaaaaaaa-aaaa-4aaa-8aaa-aaaaaaaaaaaa";

const ENV: OpEnv = OpEnv {
    valid_video_id: |id| id.len() == 11 && id.bytes().all(|b| b.is_ascii_alphanumeric()),
    video_thumbnails: |_| Vec::new(),
};

/// splitmix64: tohumu yazılan rastgele sıra.
struct Rng(u64);

impl Rng {
    fn next(&mut self) -> u64 {
        self.0 = self.0.wrapping_add(0x9e37_79b9_7f4a_7c15);
        let mut z = self.0;
        z = (z ^ (z >> 30)).wrapping_mul(0xbf58_476d_1ce4_e5b9);
        z = (z ^ (z >> 27)).wrapping_mul(0x94d0_49bb_1331_11eb);
        z ^ (z >> 31)
    }

    fn below(&mut self, n: usize) -> usize {
        usize::try_from(self.next() % n as u64).unwrap()
    }
}

fn song(n: usize) -> Track {
    Track {
        id: format!("song{n:07}"),
        provider: "ytmusic".into(),
        title: format!("Şarkı {n}"),
        artists: Vec::new(),
        album: None,
        duration_ms: Some(180_000),
        thumbnails: Vec::new(),
        explicit: false,
        view_count: None,
    }
}

fn songs(range: std::ops::Range<usize>) -> Vec<Track> {
    range.map(song).collect()
}

fn computer() -> Store {
    let s = Store::open_in_memory().unwrap();
    s.lan_host_state(HOST).unwrap();
    s
}

struct Phone {
    s: Store,
    dev: String,
}

fn pair_store(hub: &Store, s: Store, n: u8) -> Phone {
    let dev = format!("dddddddd-dddd-4ddd-8ddd-dddddddddd{n:02}");
    hub.lan_add_device_with_perms(&dev, "Telefon", &[n; 32], true, true, None)
        .unwrap();
    s.lan_host_put(&LanHostRecord {
        host_id: HOST.into(),
        label: "Bilgisayar".into(),
        address: "192.168.1.5".into(),
        port: 1,
        fingerprint: "f".into(),
        device_id: dev.clone(),
        paired_at: 1,
        active_snapshot: None,
        catalog_revision: 0,
        refreshed_at: None,
        stale: false,
    })
    .unwrap();
    s.lan_set_account_home(HOST).unwrap();
    Phone { s, dev }
}

fn pair(hub: &Store, n: u8) -> Phone {
    pair_store(hub, Store::open_in_memory().unwrap(), n)
}

fn wire<T: serde::Serialize + serde::de::DeserializeOwned>(v: &T) -> T {
    let bytes = serde_json::to_vec(v).unwrap();
    assert!(bytes.len() <= MAX_SYNC_BODY, "{} bayt", bytes.len());
    serde_json::from_slice(&bytes).unwrap()
}

fn ask(p: &Phone, hub: &Store, req: &ClientRequest) -> Result<HubOutcome, SyncRefused> {
    hub.sync_hub(&p.dev, HOST, &wire(&req.body), &ENV).unwrap()
}

/// Bir turda taşınanlar.
#[derive(Debug, Default, PartialEq, Eq)]
struct Carried {
    steps: usize,
    up: usize,
    down: usize,
    held: usize,
}

fn round(p: &Phone, hub: &Store) -> Carried {
    let mut c = Carried::default();
    p.s.sync_events_unsure(HOST).unwrap();
    loop {
        c.steps += 1;
        assert!(c.steps < 200, "tur bitmiyor");
        let req = p.s.sync_client_request(HOST, &ENV).unwrap().unwrap();
        if hub.sync_events_seq_for(&p.dev).is_none() {
            assert!(no_history(&req.body), "izinsiz gitti");
        }
        let out = ask(p, hub, &req).unwrap();
        c.up += req.body.records.len();
        c.down += out.response.records.len();
        c.held += out.summary.deletions_held + out.summary.history_held;
        let step =
            p.s.sync_client_response(HOST, &req, &wire(&out.response), &ENV)
                .unwrap();
        c.held += step.held + step.history_held;
        if !step.again {
            return c;
        }
    }
}

/// Tele yazılan istekte hiçbir dinleme ve temizleme çizgisi yok.
fn no_history(body: &SyncRequest) -> bool {
    let body = serde_json::to_value(body).unwrap();
    body["streams"].as_array().is_none_or(|all| {
        all.iter().all(|s| {
            s["events"].as_array().is_none_or(Vec::is_empty) && s["mark"].as_i64().unwrap_or(0) == 0
        })
    })
}

fn likes(s: &Store) -> BTreeMap<String, i64> {
    s.conn()
        .prepare("SELECT provider || ':' || id, liked_at FROM liked")
        .unwrap()
        .query_map([], |r| Ok((r.get(0)?, r.get(1)?)))
        .unwrap()
        .collect::<Result<_, _>>()
        .unwrap()
}

fn has(s: &Store, n: usize) -> bool {
    s.is_liked("ytmusic", &song(n).id).unwrap()
}

fn unlike(s: &Store, n: usize) {
    s.unlike("ytmusic", &song(n).id).unwrap();
}

fn number(s: &Store, sql: &str) -> i64 {
    s.conn().query_row(sql, [], |r| r.get(0)).unwrap()
}

/// Yakınsadıktan sonra turlar kayıt taşımaz ve iki taraf aynı sırayı gösterir.
fn settled(hub: &Store, phones: &[&Phone]) {
    for p in phones {
        let c = round(p, hub);
        assert_eq!(
            (c.up, c.down, c.steps),
            (0, 0, 1),
            "yakınsadıktan sonra trafik"
        );
        assert!(!p.s.sync_client_dirty(HOST));
        assert!(!p.s.sync_client_behind(HOST, hub.sync_seq_for(&p.dev).unwrap()));
        assert_eq!(likes(&p.s), likes(hub));
    }
}

fn versions(s: &Store) -> Vec<(String, i64, String, bool)> {
    s.conn()
        .prepare("SELECT key, stamp, origin, deleted FROM sync_record ORDER BY key")
        .unwrap()
        .query_map([], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?)))
        .unwrap()
        .collect::<Result<_, _>>()
        .unwrap()
}

#[test]
fn the_first_merge_joins_both_sides_and_later_rounds_are_silent() {
    let hub = computer();
    hub.like_new(&songs(0..5)).unwrap();
    let p = pair(&hub, 1);
    p.s.like_new(&songs(3..9)).unwrap();
    assert!(!p.s.sync_likes_by_records(HOST));
    round(&p, &hub);
    assert!(p.s.sync_likes_by_records(HOST));
    assert_eq!(likes(&hub).len(), 9);
    settled(&hub, &[&p]);
    // Sıra da aynı: beğenilme zamanı.
    let first = &p.s.liked().unwrap()[0];
    p.s.unlike(&first.provider, &first.id).unwrap();
    round(&p, &hub);
    assert_eq!(likes(&hub).len(), 8);
    hub.like(&song(20)).unwrap();
    round(&p, &hub);
    assert!(has(&p.s, 20));
    settled(&hub, &[&p]);
}

#[test]
fn random_edits_and_broken_transfers_converge() {
    for seed in 0..24u64 {
        for count in [1u8, 2] {
            let mut rng = Rng(seed * 2 + u64::from(count));
            let hub = computer();
            let phones: Vec<Phone> = (1..=count).map(|n| pair(&hub, n)).collect();
            let edit = |s: &Store, rng: &mut Rng| {
                let n = rng.below(12);
                match rng.below(4) {
                    0 | 1 => s.like(&song(n)).unwrap(),
                    2 => unlike(s, n),
                    _ => drop(s.like_new(&songs(n..n + 2)).unwrap()),
                }
            };
            for p in &phones {
                for _ in 0..rng.below(6) {
                    edit(&p.s, &mut rng);
                }
            }
            for _ in 0..120 {
                let p = &phones[rng.below(phones.len())];
                match rng.below(8) {
                    0 | 1 => edit(&hub, &mut rng),
                    2 | 3 => edit(&p.s, &mut rng),
                    // Saat kayması: bir sonraki yanıt düzeltir.
                    4 => p.s.sync_skew_for_test((rng.below(41) as i64 - 20) * 60_000),
                    // İstek ulaştı, yanıt kayboldu; ya da istek iki kez geldi.
                    5 => {
                        let req = p.s.sync_client_request(HOST, &ENV).unwrap().unwrap();
                        ask(p, &hub, &req).unwrap();
                        if rng.below(2) == 0 {
                            let out = ask(p, &hub, &req).unwrap();
                            p.s.sync_client_response(HOST, &req, &wire(&out.response), &ENV)
                                .unwrap();
                        }
                    }
                    // İstek hiç ulaşmadı.
                    6 => drop(p.s.sync_client_request(HOST, &ENV).unwrap()),
                    _ => drop(round(p, &hub)),
                }
            }
            // İki geçiş: ilki herkesin sözünü bilgisayara, ikincisi öbür cihazlara taşır.
            for _ in 0..2 {
                for p in &phones {
                    round(p, &hub);
                }
            }
            settled(&hub, &phones.iter().collect::<Vec<_>>());
            for p in &phones {
                assert_eq!(
                    versions(&p.s),
                    versions(&hub),
                    "tohum {seed}, {count} telefon"
                );
            }
        }
    }
}

#[test]
fn the_last_edit_wins_whatever_arrives_first() {
    let hub = computer();
    let (a, b) = (pair(&hub, 1), pair(&hub, 2));
    a.s.like(&song(1)).unwrap();
    round(&a, &hub);
    round(&b, &hub);
    // İkisi de çevrimdışı: önce A kaldırır, bir dakika sonra B kaldırıp yeniden beğenir.
    unlike(&a.s, 1);
    b.s.sync_skew_for_test(60_000);
    unlike(&b.s, 1);
    b.s.like(&song(1)).unwrap();
    round(&b, &hub);
    round(&a, &hub);
    assert!(has(&hub, 1) && has(&a.s, 1) && has(&b.s, 1));
    // Tersi: sonraki söz kaldırma.
    a.s.like(&song(2)).unwrap();
    round(&a, &hub);
    round(&b, &hub);
    b.s.sync_skew_for_test(60_000);
    unlike(&b.s, 2);
    unlike(&a.s, 2);
    a.s.like(&song(2)).unwrap();
    round(&a, &hub);
    round(&b, &hub);
    round(&a, &hub);
    assert!(!has(&hub, 2) && !has(&a.s, 2) && !has(&b.s, 2));
    settled(&hub, &[&a, &b]);
}

#[test]
fn a_device_away_for_long_does_not_bring_a_deleted_like_back() {
    let hub = computer();
    let (a, b) = (pair(&hub, 1), pair(&hub, 2));
    a.s.like_new(&songs(0..3)).unwrap();
    round(&a, &hub);
    round(&b, &hub);
    unlike(&a.s, 1);
    round(&a, &hub);
    b.s.like(&song(7)).unwrap();
    round(&b, &hub);
    round(&a, &hub);
    assert!(!has(&hub, 1) && !has(&b.s, 1) && has(&a.s, 7));
    settled(&hub, &[&a, &b]);
}

#[test]
fn five_thousand_likes_sync_within_the_limits() {
    let hub = computer();
    hub.like_new(&songs(0..3000)).unwrap();
    let p = pair(&hub, 1);
    p.s.like_new(&songs(2000..5000)).unwrap();
    let at = std::time::Instant::now();
    let c = round(&p, &hub);
    println!("5000 beğeni: {:?}, {c:?}", at.elapsed());
    assert_eq!(likes(&hub).len(), 5000);
    settled(&hub, &[&p]);
}

fn told(p: &Phone, n: usize) {
    p.s.conn()
        .execute(
            "INSERT INTO lan_like_notes (host_id, provider, song_id, hidden, noted_at)
             VALUES (?1, 'ytmusic', ?2, 0, 1)",
            [HOST, song(n).id.as_str()],
        )
        .unwrap();
}

#[test]
fn ghost_likes_wait_for_the_answer() {
    for keep in [true, false] {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("t.db");
        let hub = computer();
        hub.like(&song(0)).unwrap();
        let p = pair_store(&hub, Store::open(&path).unwrap(), 1);
        // 1 ve 2 bilgisayara gitmişti, orada artık yok; 3 yalnız telefonda.
        p.s.like_new(&songs(0..4)).unwrap();
        for n in [0, 1, 2] {
            told(&p, n);
        }
        round(&p, &hub);
        assert_eq!(p.s.sync_status(HOST).ghosts, 2);
        assert!(has(&hub, 3), "yalnız telefondaki beğeni sorulmadan eklenir");
        assert!(
            !has(&hub, 1) && has(&p.s, 1),
            "yanıtsız ne eklenir ne silinir"
        );
        // Soru uygulama kapanınca kaybolmaz.
        let p = Phone {
            s: Store::open(&path).unwrap(),
            dev: p.dev,
        };
        round(&p, &hub);
        assert_eq!(p.s.sync_ghosts(HOST).unwrap().len(), 2);
        assert!(!has(&hub, 1));
        // Kullanıcı birini kendisi kaldırırsa soru konusu olmaktan çıkar.
        unlike(&p.s, 2);
        assert_eq!(
            p.s.sync_answer_ghosts(HOST, p.s.sync_status(HOST).ghosts_id, keep)
                .unwrap(),
            1
        );
        round(&p, &hub);
        assert_eq!((has(&hub, 1), has(&p.s, 1)), (keep, keep));
        assert!(!has(&hub, 2) && !has(&p.s, 2));
        assert_eq!(p.s.sync_status(HOST).ghosts, 0);
        settled(&hub, &[&p]);
    }
}

#[test]
fn a_like_deleted_on_the_computer_before_the_first_merge_is_asked_too() {
    let hub = computer();
    let a = pair(&hub, 1);
    a.s.like(&song(1)).unwrap();
    round(&a, &hub);
    unlike(&hub, 1);
    // İkinci telefon aynı şarkıyı kendisi beğenmiş: bilgisayar ondan hiç duymadı.
    let b = pair(&hub, 2);
    b.s.like(&song(1)).unwrap();
    round(&b, &hub);
    assert!(
        has(&b.s, 1) && has(&hub, 1),
        "telefonun kendi beğenisi kalır"
    );
    // İlk telefon yeniden eşleşir: onunki daha önce paylaşılmıştı.
    unlike(&hub, 1);
    a.s.sync_client_off(HOST).unwrap();
    a.s.like(&song(5)).unwrap();
    round(&a, &hub);
    assert_eq!(a.s.sync_status(HOST).ghosts, 1);
    assert!(has(&a.s, 1) && !has(&hub, 1) && has(&hub, 5));
}

#[test]
fn mass_deletion_waits_and_can_be_refused() {
    for apply in [true, false] {
        for from_phone in [true, false] {
            let hub = computer();
            hub.like_new(&songs(0..120)).unwrap();
            let p = pair(&hub, 1);
            round(&p, &hub);
            let (src, dst, peer) = if from_phone {
                (&p.s, &hub, p.dev.as_str())
            } else {
                (&hub, &p.s, HOST)
            };
            // Parça parça: ilk 40 geçer, sonrakiler birlikte sınırı aşar.
            for n in 0..40 {
                unlike(src, n);
            }
            assert_eq!(round(&p, &hub).held, 0);
            for n in 40..80 {
                unlike(src, n);
            }
            assert_eq!(round(&p, &hub).held, 40);
            assert_eq!(likes(dst).len(), 80);
            let st = dst.sync_status(peer);
            assert_eq!((st.brake, st.undoable), (40, 40));
            // Yanıtsızken sonraki silme de bekler, yeni beğeni geçer.
            unlike(src, 80);
            src.like(&song(500)).unwrap();
            assert_eq!(round(&p, &hub).held, 1);
            assert!(has(dst, 80) && has(dst, 500));
            assert_eq!(dst.sync_brake_tracks(peer).unwrap().len(), 41);
            dst.sync_answer_brake(peer, dst.sync_status(peer).brake_id, apply)
                .unwrap();
            round(&p, &hub);
            assert_eq!(likes(&hub).len(), if apply { 40 } else { 121 });
            assert_eq!(dst.sync_status(peer).brake, 0);
            settled(&hub, &[&p]);
        }
    }
}

#[test]
fn deletions_can_be_undone() {
    let hub = computer();
    hub.like_new(&songs(0..6)).unwrap();
    let p = pair(&hub, 1);
    round(&p, &hub);
    let before = likes(&hub);
    for n in 0..4 {
        unlike(&p.s, n);
    }
    round(&p, &hub);
    assert_eq!(hub.sync_status(&p.dev).undoable, 4);
    let shown = hub.sync_status(&p.dev).undo_id;
    assert_eq!(hub.sync_undo_deletions(&p.dev, shown).unwrap(), 4);
    // İkinci dokunuş hiçbir şey yapmaz.
    assert_eq!(hub.sync_undo_deletions(&p.dev, shown).unwrap(), 0);
    round(&p, &hub);
    assert_eq!(likes(&p.s), before);
    assert_eq!(hub.sync_status(&p.dev).undoable, 0);
    settled(&hub, &[&p]);
}

#[test]
fn a_device_without_permission_gets_and_changes_nothing() {
    let hub = computer();
    hub.like(&song(1)).unwrap();
    let p = pair(&hub, 1);
    p.s.like(&song(2)).unwrap();
    let req = p.s.sync_client_request(HOST, &ENV).unwrap().unwrap();
    hub.lan_set_device_edit(&p.dev, false).unwrap();
    assert_eq!(hub.sync_seq_for(&p.dev), None);
    assert_eq!(ask(&p, &hub, &req).unwrap_err(), SyncRefused::Off);
    // Tek başına eşitleme izni beğeniler için yeter.
    assert!(hub.lan_set_device_sync(&p.dev, true).unwrap());
    round(&p, &hub);
    assert!(has(&hub, 2));
    // Tur ortasında kaldırılan izin.
    p.s.like(&song(3)).unwrap();
    let req = p.s.sync_client_request(HOST, &ENV).unwrap().unwrap();
    assert_eq!(req.body.records.len(), 1);
    hub.lan_revoke_device(&p.dev).unwrap();
    assert_eq!(ask(&p, &hub, &req).unwrap_err(), SyncRefused::Unauthorized);
    assert!(!has(&hub, 3));
    assert_eq!(number(&hub, "SELECT COUNT(*) FROM sync_peer"), 0);
    // Telefon eski yola döner; beğenileri yerinde.
    assert!(p.s.sync_client_off(HOST).unwrap());
    assert!(!p.s.sync_likes_by_records(HOST));
    assert_eq!(likes(&p.s).len(), 3);
}

#[test]
fn another_identity_cannot_use_the_device() {
    let hub = computer();
    let p = pair(&hub, 1);
    round(&p, &hub);
    let mut req = p.s.sync_client_request(HOST, &ENV).unwrap().unwrap();
    req.body.client_id = "99999999-9999-4999-8999-999999999999".into();
    assert_eq!(
        ask(&p, &hub, &req).unwrap_err(),
        SyncRefused::ClientMismatch
    );
}

#[test]
fn a_wrong_clock_is_refused_and_repaired_by_the_sender() {
    let hub = computer();
    let p = pair(&hub, 1);
    round(&p, &hub);
    // Telefonun saati bir gün ileride.
    p.s.sync_skew_for_test(86_400_000);
    p.s.like(&song(1)).unwrap();
    let req = p.s.sync_client_request(HOST, &ENV).unwrap().unwrap();
    let out = ask(&p, &hub, &req).unwrap();
    assert_eq!(out.response.rejected[0].code, "clock_skew");
    assert!(!has(&hub, 1));
    let step =
        p.s.sync_client_response(HOST, &req, &wire(&out.response), &ENV)
            .unwrap();
    assert!(step.clock_warning && step.again);
    round(&p, &hub);
    assert!(has(&hub, 1));
    let stamp = number(&hub, "SELECT stamp FROM sync_record");
    assert!((stamp - wall_ms() / 1000).abs() < 5);
    settled(&hub, &[&p]);
    assert!(!p.s.sync_status(HOST).clock_warning);
}

/// Bağlantı kaldırılıp yeniden eşleşilince arada bilgisayarda kaldırılan beğeni ne sessizce silinir
/// ne de geri eklenir: sorulur.
#[test]
fn pairing_again_asks_about_what_was_removed_meanwhile() {
    let hub = computer();
    let p = pair(&hub, 1);
    hub.like_new(&songs(0..3)).unwrap();
    round(&p, &hub);
    p.s.lan_host_remove(HOST).unwrap();
    hub.lan_revoke_device(&p.dev).unwrap();
    assert_eq!(
        likes(&p.s).len(),
        3,
        "ayrılınca iki taraf da verisini korur"
    );
    unlike(&hub, 1);
    unlike(&p.s, 2);
    let p = pair_store(&hub, p.s, 2);
    round(&p, &hub);
    assert_eq!(p.s.sync_status(HOST).ghosts, 1);
    assert!(has(&p.s, 1) && !has(&hub, 1));
    assert!(!has(&hub, 2), "ayrıyken telefonda kaldırılan da geçer");
    p.s.sync_answer_ghosts(HOST, p.s.sync_status(HOST).ghosts_id, false)
        .unwrap();
    round(&p, &hub);
    assert_eq!(likes(&hub).len(), 1);
    settled(&hub, &[&p]);
}

/// Hesap evi başka bir bilgisayara geçince eski ev kayıt modundan çıkar, telefonun beğenileri kalır
/// ve yeni bilgisayarda olmayanlar sorulmadan eklenmez.
#[test]
fn another_account_home_starts_its_own_first_merge() {
    const OTHER: &str = "22222222-2222-4222-8222-222222222222";
    let hub = computer();
    let p = pair(&hub, 1);
    hub.like_new(&songs(0..3)).unwrap();
    round(&p, &hub);
    let other = Store::open_in_memory().unwrap();
    other.lan_host_state(OTHER).unwrap();
    other.like(&song(7)).unwrap();
    other
        .lan_add_device_with_perms(&p.dev, "Telefon", &[9; 32], true, true, None)
        .unwrap();
    let mut rec = p.s.lan_hosts().unwrap().remove(0);
    rec.host_id = OTHER.into();
    p.s.lan_host_put(&rec).unwrap();
    p.s.lan_set_account_home(OTHER).unwrap();
    assert!(!p.s.sync_likes_by_records(HOST));
    assert!(!p.s.sync_likes_by_records(OTHER));
    let go = || {
        for _ in 0..20 {
            let req = p.s.sync_client_request(OTHER, &ENV).unwrap().unwrap();
            let out = other
                .sync_hub(&p.dev, OTHER, &wire(&req.body), &ENV)
                .unwrap()
                .unwrap();
            let step =
                p.s.sync_client_response(OTHER, &req, &wire(&out.response), &ENV)
                    .unwrap();
            if !step.again {
                return;
            }
        }
        panic!("tur bitmiyor");
    };
    go();
    assert!(p.s.sync_likes_by_records(OTHER));
    assert_eq!((likes(&p.s).len(), likes(&other).len()), (4, 1));
    assert_eq!(p.s.sync_status(OTHER).ghosts, 3);
    p.s.sync_answer_ghosts(OTHER, p.s.sync_status(OTHER).ghosts_id, true)
        .unwrap();
    go();
    assert_eq!(likes(&other), likes(&p.s));
    assert_eq!(likes(&hub).len(), 3, "eski bilgisayara dokunulmaz");
}

/// Saati düzeltilen silme, aynı saniyede bilgisayara gitmiş beğeniyle aynı damgaya düşerse iki
/// taraf ayrı kalmaz.
#[test]
fn a_corrected_edit_with_the_same_version_still_converges() {
    let hub = computer();
    let p = pair(&hub, 1);
    round(&p, &hub);
    p.s.like(&song(1)).unwrap();
    round(&p, &hub);
    let same = number(&hub, "SELECT stamp FROM sync_record");
    unlike(&p.s, 1);
    p.s.conn()
        .execute("UPDATE sync_record SET stamp = ?1", [same])
        .unwrap();
    round(&p, &hub);
    assert!(!has(&hub, 1) && !has(&p.s, 1));
    settled(&hub, &[&p]);
}

#[test]
fn a_shared_record_with_a_future_stamp_waits() {
    let hub = computer();
    let p = pair(&hub, 1);
    hub.like(&song(1)).unwrap();
    round(&p, &hub);
    // Bilgisayarın saati ilerideyken paylaşılmış; sonra saat düzeltilmiş.
    let ahead = wall_ms() / 1000 + 5_000;
    for s in [&hub, &p.s] {
        s.conn()
            .execute("UPDATE sync_record SET stamp = ?1, shared = 1", [ahead])
            .unwrap();
    }
    unlike(&hub, 1);
    let c = round(&p, &hub);
    assert_eq!(c.down, 1);
    assert!(has(&p.s, 1), "ileri damga uygulanmaz");
    assert!(p.s.sync_status(HOST).clock_warning);
}

#[test]
fn bad_records_drop_only_themselves() {
    let hub = computer();
    let p = pair(&hub, 1);
    round(&p, &hub);
    let now = wall_ms() / 1000;
    let rec = |key: &str, extra: serde_json::Value| {
        let mut v = serde_json::json!({
            "kind": "like", "key": key, "stamp": now,
            "origin": "77777777-7777-4777-8777-777777777777",
            "value": {"title": "x", "liked_at": now}
        });
        for (k, e) in extra.as_object().unwrap() {
            v[k] = e.clone();
        }
        v
    };
    use serde_json::json;
    let mut req = p.s.sync_client_request(HOST, &ENV).unwrap().unwrap();
    req.body.records = vec![
        json!("metin"),
        rec("yt:song0000001", json!({"kind": "history"})),
        rec("yt:../../etc", json!({})),
        rec("file:22222222-2222-4222-8222-222222222222:x", json!({})),
        rec("yt:song0000002", json!({"origin": "ben"})),
        rec("yt:song0000003", json!({"stamp": -1})),
        rec("yt:song0000004", json!({"stamp": now + 100_000})),
        rec("yt:song0000005", json!({"value": null})),
        rec(
            "yt:song0000006",
            json!({"value": {"title": "x", "liked_at": "dün"}}),
        ),
        rec(
            "yt:song0000007",
            json!({"value": {"title": "x".repeat(9000), "liked_at": 1}}),
        ),
        rec(
            "yt:song0000008",
            json!({"value": {"title": "a\u{202e}\u{7}b".repeat(100), "liked_at": now + 9_000_000}}),
        ),
    ];
    let out = ask(&p, &hub, &req).unwrap();
    let codes: Vec<(usize, &str)> = out
        .response
        .rejected
        .iter()
        .map(|r| (r.i, r.code.as_str()))
        .collect();
    assert_eq!(
        codes,
        [
            (0, "bad_record"),
            (1, "unsupported_kind"),
            (2, "bad_record"),
            (3, "bad_record"),
            (4, "bad_record"),
            (5, "bad_record"),
            (6, "clock_skew"),
            (7, "bad_record"),
            (8, "bad_record"),
            (9, "too_large"),
        ]
    );
    let liked = hub.liked().unwrap();
    assert_eq!(liked.len(), 1);
    assert!(liked[0].title.chars().count() <= 256);
    assert!(!liked[0].title.contains(['\u{202e}', '\u{7}']));
    assert!(likes(&hub).values().all(|at| *at <= now + 5));
}

#[test]
fn a_bad_answer_changes_nothing() {
    let hub = computer();
    hub.like(&song(1)).unwrap();
    let p = pair(&hub, 1);
    let req = p.s.sync_client_request(HOST, &ENV).unwrap().unwrap();
    let good = ask(&p, &hub, &req).unwrap().response;
    let broken: [fn(&mut SyncResponse); 4] = [
        |r| r.generation = "x".into(),
        |r| r.next = -1,
        |r| {
            r.more = true;
            r.next = 0;
        },
        |r| r.records = vec![r.records[0].clone(); MAX_SYNC_RECORDS + 1],
    ];
    for f in broken {
        let mut r = good.clone();
        f(&mut r);
        assert!(p.s.sync_client_response(HOST, &req, &r, &ENV).is_err());
        assert!(!has(&p.s, 1) && !p.s.sync_likes_by_records(HOST));
    }
    // Yanıt gelirken bilgisayar unutuldu.
    p.s.lan_host_remove(HOST).unwrap();
    assert!(p.s.sync_client_response(HOST, &req, &good, &ENV).is_err());
    assert!(!has(&p.s, 1));
}

#[test]
fn a_computer_restored_from_an_old_state_starts_over_without_loss() {
    let hub = computer();
    let p = pair(&hub, 1);
    hub.like_new(&songs(0..3)).unwrap();
    round(&p, &hub);
    p.s.like(&song(5)).unwrap();
    // Bilgisayarda eşitleme durumu sıfırlandı (yedekten dönüldü).
    hub.conn()
        .execute_batch(
            "DELETE FROM sync_record; DELETE FROM sync_peer; DELETE FROM sync_self;
             DELETE FROM liked WHERE id = 'song0000002';",
        )
        .unwrap();
    round(&p, &hub);
    assert_eq!(likes(&hub).len(), 4);
    settled(&hub, &[&p]);
}

fn local_file(s: &Store, published: bool) -> Track {
    s.add_local_root("root", "C:/Music", "Music", None).unwrap();
    let file = LocalTrackRecord {
        id: FILE.into(),
        root_id: "root".into(),
        rel_path: "gizli/yol.mp3".into(),
        size_bytes: 10,
        mtime_ms: 1,
        container: "mp3".into(),
        duration_ms: Some(1000),
        title: "Dosya".into(),
        artists: vec![],
        album: None,
        album_artist: None,
        disc_no: None,
        track_no: None,
        year: None,
        tag_sig: "s".into(),
        cover_key: None,
        native_file_key: None,
        available: true,
    };
    s.local_upsert_tracks(std::slice::from_ref(&file)).unwrap();
    s.lan_set_root_published("root", published).unwrap();
    file.to_track()
}

#[test]
fn files_sync_only_when_shared_and_without_their_path() {
    let hub = computer();
    let file = local_file(&hub, false);
    hub.like(&file).unwrap();
    let p = pair(&hub, 1);
    // Telefonun kendi dosyası.
    let own = local_file(&p.s, false);
    p.s.like(&own).unwrap();
    let c = round(&p, &hub);
    assert_eq!((c.up, c.down), (0, 0));
    assert_eq!(likes(&hub).len(), 1);
    // Klasör paylaşılınca kendiliğinden gider.
    hub.lan_set_root_published("root", true).unwrap();
    let req = p.s.sync_client_request(HOST, &ENV).unwrap().unwrap();
    let out = ask(&p, &hub, &req).unwrap();
    let text = serde_json::to_string(&out.response).unwrap();
    assert!(text.contains(FILE) && !text.contains("yol.mp3"), "{text}");
    p.s.sync_client_response(HOST, &req, &out.response, &ENV)
        .unwrap();
    let mirrored = crate::lan_track_id(HOST, FILE);
    assert!(p.s.is_liked("lan", &mirrored).unwrap());
    // Telefonda kaldırılınca bilgisayardaki dosyanın beğenisi kalkar; telefonunki yerinde.
    p.s.unlike("lan", &mirrored).unwrap();
    round(&p, &hub);
    assert!(!hub.is_liked("local", FILE).unwrap());
    assert!(p.s.is_liked("local", FILE).unwrap());
}

fn set_op(n: usize) -> LibraryOp {
    LibraryOp::LikeSet {
        track: OpTrack::Ytmusic {
            id: song(n).id,
            title: song(n).title,
            artists: Vec::new(),
            album: None,
            duration_ms: None,
        },
    }
}

fn raw(n: usize, op: &LibraryOp) -> RawOp {
    RawOp {
        op_id: format!("00000000-0000-4000-8000-{n:012}"),
        base_revision: 0,
        client_ts_ms: 0,
        op: serde_json::to_value(op).unwrap(),
    }
}

#[test]
fn an_old_phone_and_a_new_one_share_the_computer() {
    let hub = computer();
    let (old, new) = (pair(&hub, 1), pair(&hub, 2));
    round(&new, &hub);
    let send = |n: usize, op: LibraryOp| {
        let out = hub
            .apply_library_ops(
                &OpsRequest {
                    device_id: &old.dev,
                    client_id: None,
                    acked_through: 0,
                    ops: &[raw(n, &op)],
                },
                &ENV,
            )
            .unwrap();
        assert_eq!(out.results[0].status, crate::OpStatus::Applied);
    };
    send(1, set_op(1));
    round(&new, &hub);
    assert!(has(&new.s, 1));
    send(
        2,
        LibraryOp::LikeUnset {
            track: match set_op(1) {
                LibraryOp::LikeSet { track } => track.key(),
                _ => unreachable!(),
            },
        },
    );
    round(&new, &hub);
    assert!(!has(&new.s, 1));
    // Yeni telefonun beğenisini eski telefon katalogdan görür.
    new.s.like(&song(2)).unwrap();
    round(&new, &hub);
    assert_eq!(hub.lan_account_likes_before(0, 10).unwrap().len(), 1);
}

#[test]
fn waiting_old_edits_become_records() {
    let hub = computer();
    hub.like_new(&songs(0..2)).unwrap();
    let p = pair(&hub, 1);
    let unset = LibraryOp::LikeUnset {
        track: match set_op(0) {
            LibraryOp::LikeSet { track } => track.key(),
            _ => unreachable!(),
        },
    };
    p.s.lan_outbox_enqueue(HOST, vec![set_op(5), unset])
        .unwrap()
        .unwrap();
    round(&p, &hub);
    assert!(has(&hub, 5) && has(&p.s, 5), "bekleyen beğeni kaybolmaz");
    assert!(
        !has(&hub, 0) && !has(&p.s, 0),
        "bekleyen kaldırma kaybolmaz"
    );
    assert!(has(&p.s, 1));
    assert_eq!(p.s.sync_status(HOST).ghosts, 0);
    assert_eq!(number(&p.s, "SELECT COUNT(*) FROM lan_outbox"), 0);
    // Artık kalbe basmak giden kutusuna yazmaz.
    let host = crate::PhoneHost {
        host_id: HOST.into(),
        takes_ops: true,
        song: match set_op(6) {
            LibraryOp::LikeSet { track } => Some(track),
            _ => None,
        },
    };
    p.s.phone_set_like(&song(6), true, &[host]).unwrap();
    assert_eq!(number(&p.s, "SELECT COUNT(*) FROM lan_outbox"), 0);
    assert!(p.s.sync_client_dirty(HOST));
    round(&p, &hub);
    assert!(has(&hub, 6));
    settled(&hub, &[&p]);
}

#[test]
fn the_library_move_leaves_the_likes_to_the_records() {
    let hub = computer();
    let p = pair(&hub, 1);
    p.s.like_new(&songs(0..3)).unwrap();
    let env = crate::MigEnv {
        valid_video_id: ENV.valid_video_id,
    };
    assert_eq!(
        p.s.lan_migration_preview(HOST, &env)
            .unwrap()
            .likes_transferable,
        3
    );
    assert!(p.s.lan_migration_due());
    round(&p, &hub);
    assert_eq!(
        p.s.lan_migration_preview(HOST, &env)
            .unwrap()
            .likes_transferable,
        0
    );
    assert!(!p.s.lan_migration_due());
    p.s.create_playlist_with_tracks("Liste", None, &songs(0..1))
        .unwrap();
    assert!(p.s.lan_migration_due());
}

#[test]
fn mirrored_likes_are_not_counted_twice() {
    let hub = computer();
    hub.like_new(&songs(0..2)).unwrap();
    let p = pair(&hub, 1);
    let entry = |n: usize| {
        serde_json::to_string(&crate::LanEntry::Ref {
            provider: "ytmusic".into(),
            id: song(n).id,
            title: song(n).title,
            artists: Vec::new(),
            album: None,
            duration_ms: None,
        })
        .unwrap()
    };
    let mirror = |rev: i64| {
        let snap = p.s.lan_mirror_begin(HOST).unwrap();
        for n in 0..2 {
            p.s.lan_mirror_put_like(HOST, snap, n as i64, &entry(n))
                .unwrap();
        }
        p.s.lan_account_activate(HOST, snap, rev, &p.dev, 0, "")
            .unwrap();
    };
    mirror(1);
    assert_eq!(p.s.lan_effective_likes_count(HOST).unwrap(), 2);
    round(&p, &hub);
    // Eski bir yanıt beğenileri yine getirse de kullanılmaz.
    mirror(2);
    assert_eq!(p.s.lan_effective_likes_count(HOST).unwrap(), 0);
    assert_eq!(number(&p.s, "SELECT COUNT(*) FROM lan_mirror_likes"), 0);
    assert_eq!(p.s.lan_mirror_song_count(HOST).unwrap(), 2);
    assert_eq!(p.s.liked().unwrap().len(), 2);
    // Ev değişince kayıt modu biter, ayna baştan istenir.
    assert!(p.s.sync_client_off(HOST).unwrap());
    let h = p.s.lan_host(HOST).unwrap().unwrap();
    assert_eq!(h.catalog_revision, -1);
}

#[test]
fn likes_that_came_from_the_computer_are_known_as_such() {
    let hub = computer();
    hub.like_new(&songs(0..3)).unwrap();
    let p = pair(&hub, 1);
    p.s.like(&song(2)).unwrap();
    round(&p, &hub);
    hub.like(&song(4)).unwrap();
    p.s.like(&song(5)).unwrap();
    round(&p, &hub);
    let from = |s: &Store| -> Vec<String> {
        s.conn()
            .prepare("SELECT key FROM sync_record WHERE from_computer = 1 ORDER BY key")
            .unwrap()
            .query_map([], |r| r.get(0))
            .unwrap()
            .collect::<Result<_, _>>()
            .unwrap()
    };
    let key = |n: usize| format!("ytmusic:{}", song(n).id);
    assert_eq!(from(&p.s), [key(0), key(1), key(4)]);
    assert!(from(&hub).is_empty());
    // Bilgisayar silip geri alırsa bilgi kaybolmaz; telefonda beğenen sahiplenir.
    unlike(&hub, 0);
    round(&p, &hub);
    p.s.sync_undo_deletions(HOST, p.s.sync_status(HOST).undo_id)
        .unwrap();
    assert_eq!(from(&p.s), [key(0), key(1), key(4)]);
    unlike(&p.s, 1);
    p.s.like(&song(1)).unwrap();
    assert_eq!(from(&p.s), [key(0), key(4)]);
}

#[test]
fn nothing_is_set_up_without_a_pairing() {
    let dir = tempfile::tempdir().unwrap();
    let s = Store::open(&dir.path().join("t.db")).unwrap();
    s.like(&song(1)).unwrap();
    assert!(!s.sync_prepare().unwrap());
    assert_eq!(number(&s, "SELECT COUNT(*) FROM sync_record"), 0);
    assert!(!dir.path().join("t.db.esitleme-oncesi").exists());
}

#[test]
fn the_backup_comes_first_and_goes_with_the_history() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("t.db");
    let backup = dir.path().join("t.db.esitleme-oncesi");
    let hub = computer();
    let p = pair_store(&hub, Store::open(&path).unwrap(), 1);
    p.s.like(&song(1)).unwrap();
    // Yedek yazılamıyor: eşitleme açılmaz, beğeniler çalışır.
    let blocker = dir.path().join("t.db.esitleme-oncesi");
    std::fs::create_dir(&blocker).unwrap();
    assert!(!p.s.sync_prepare().unwrap());
    assert!(p.s.sync_client_request(HOST, &ENV).unwrap().is_none());
    p.s.like(&song(2)).unwrap();
    assert_eq!(number(&p.s, "SELECT COUNT(*) FROM sync_record"), 0);
    std::fs::remove_dir(&blocker).unwrap();
    assert!(p.s.sync_prepare().unwrap());
    let copy = Store::open(&backup).unwrap();
    assert_eq!(copy.liked_count().unwrap(), 2);
    assert_eq!(number(&copy, "SELECT COUNT(*) FROM sync_self"), 0);
    drop(copy);
    round(&p, &hub);
    assert!(backup.exists());
    p.s.clear_history().unwrap();
    assert!(!backup.exists());
    // Temizlemeden sonra eşitleme sürer.
    p.s.like(&song(3)).unwrap();
    round(&p, &hub);
    settled(&hub, &[&p]);
}

#[test]
fn a_stuck_flag_and_missed_edits_heal_at_start() {
    let hub = computer();
    let p = pair(&hub, 1);
    p.s.like_new(&songs(0..3)).unwrap();
    round(&p, &hub);
    p.s.conn()
        .execute("UPDATE sync_self SET applying = 1", [])
        .unwrap();
    p.s.like(&song(7)).unwrap();
    unlike(&p.s, 0);
    assert!(p.s.sync_prepare().unwrap());
    round(&p, &hub);
    // Kaçan beğeni gider; kaçan kaldırma bilinmez, veri kaybı yerine şarkı geri gelir.
    assert!(has(&hub, 7) && has(&hub, 0) && has(&p.s, 0));
    settled(&hub, &[&p]);
}

#[test]
fn equal_versions_are_idempotent() {
    let hub = computer();
    let p = pair(&hub, 1);
    round(&p, &hub);
    hub.like(&song(1)).unwrap();
    let mut conn = hub.conn();
    let tx = conn.transaction().unwrap();
    let ctx = Ctx::new(Role::Hub { host: HOST.into() }, &ENV, wall_ms() / 1000);
    let row = row_in(&tx, "like", "ytmusic:song0000001").unwrap().unwrap();
    let i = merge::Incoming {
        kind: kind("like").unwrap(),
        key: "ytmusic:song0000001".into(),
        rec: SyncRecord {
            kind: "like".into(),
            key: "yt:song0000001".into(),
            stamp: row.stamp,
            origin: row.origin,
            deleted: false,
            value: Some(serde_json::json!({"title": "x", "liked_at": ctx.now + 5})),
        },
    };
    // Gelen `liked_at` daha yeni: buradaki daha eski olan geri gönderilir, tablo değişmez.
    let m = merge::merge_in(&tx, &ctx, "x", &i).unwrap();
    assert!(!m.changed(), "{m:?}");
}

/// Yeni sürüm → 0.5.11 → yeni sürüm, aynı dosyada, saklanan gerçek 0.5.11 depo ikilisiyle.
/// `FLOWY_ESKI_YAZAR`: `sync_trigger_proof` testinin o kodla derlenmiş hali.
#[test]
#[ignore = "yalnız saklanan eski ikiliyle, elle"]
fn new_then_0511_then_new_on_one_file() {
    let old = std::env::var("FLOWY_ESKI_YAZAR").expect("FLOWY_ESKI_YAZAR");
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("t.db");
    let hub = computer();
    let p = pair_store(&hub, Store::open(&path).unwrap(), 1);
    let mut both = song(1);
    both.id = "ortak".into();
    p.s.like(&both).unwrap();
    p.s.like_new(&songs(0..3)).unwrap();
    round(&p, &hub);
    let dev = p.dev.clone();
    drop(p);
    let run = std::process::Command::new(old)
        .args(["eski_yazar", "--exact", "--ignored", "--nocapture"])
        .env("FLOWY_ESKI_YAZAR_DB", &path)
        .output()
        .unwrap();
    let text = String::from_utf8_lossy(&run.stdout);
    assert!(run.status.success() && text.contains("1 passed"), "{text}");
    let p = Phone {
        s: Store::open(&path).unwrap(),
        dev,
    };
    let rows: Vec<(String, bool)> = p
        .s
        .conn()
        .prepare("SELECT key, deleted FROM sync_record WHERE key NOT LIKE '%song%' ORDER BY key")
        .unwrap()
        .query_map([], |r| Ok((r.get(0)?, r.get(1)?)))
        .unwrap()
        .collect::<Result<_, _>>()
        .unwrap();
    assert_eq!(
        rows,
        [
            ("ytmusic:eski-begeni".to_string(), false),
            ("ytmusic:eski-toplu1".to_string(), false),
            ("ytmusic:eski-toplu2".to_string(), false),
            ("ytmusic:ortak".to_string(), true),
        ],
        "0.5.11'in ekleme ve kaldırmaları yakalandı"
    );
    round(&p, &hub);
    assert_eq!(likes(&p.s).len(), 6);
}
