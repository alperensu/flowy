//! Birinci inceleme turunun bulguları (N1-N12, S1-S6): her biri önce başarısız olan bir testtir.

use super::*;

const DAY: i64 = 86_400;

fn brake_answer(s: &Store, peer: &str, apply: bool) -> usize {
    let shown = s.sync_status(peer).brake_id;
    s.sync_answer_brake(peer, shown, apply).unwrap()
}

fn undo(s: &Store, peer: &str) -> usize {
    let shown = s.sync_status(peer).undo_id;
    s.sync_undo_deletions(peer, shown).unwrap()
}

/// Bütün cihazlarda zaman `secs` ilerler (telefonlar bilgisayarın saatini izler).
pub(super) fn later(hub: &Store, phones: &[&Phone], secs: i64) {
    let ms = number(hub, "SELECT clock_offset_ms FROM sync_self") + secs * 1000;
    hub.sync_skew_for_test(ms);
    for p in phones {
        p.s.sync_skew_for_test(ms);
    }
}

fn age_undo(s: &Store, secs: i64) {
    s.conn()
        .execute("UPDATE sync_overwritten SET at = at - ?1", [secs])
        .unwrap();
}

fn joined(n: std::ops::Range<usize>) -> (Store, Phone) {
    let hub = computer();
    hub.like_new(&songs(n)).unwrap();
    let p = pair(&hub, 1);
    round(&p, &hub);
    (hub, p)
}

#[test]
fn an_unlike_after_the_clock_is_corrected_stays_on_every_device() {
    for on_phone in [false, true] {
        let (hub, p) = joined(0..3);
        let q = pair(&hub, 2);
        round(&q, &hub);
        hub.sync_skew_for_test(5_000_000);
        hub.like(&song(7)).unwrap();
        round(&p, &hub);
        assert!(has(&p.s, 7));
        // Saat düzeltilir, şarkı kaldırılır.
        hub.sync_skew_for_test(0);
        round(&p, &hub);
        unlike(if on_phone { &p.s } else { &hub }, 7);
        for _ in 0..2 {
            round(&p, &hub);
            round(&q, &hub);
        }
        assert!(!has(&hub, 7) && !has(&p.s, 7), "telefonda: {on_phone}");
        // Zaman ileri damgayı geçer: şarkı kendiliğinden dönmez.
        later(&hub, &[&p, &q], 6_000);
        for _ in 0..2 {
            round(&p, &hub);
            round(&q, &hub);
        }
        for s in [&hub, &p.s, &q.s] {
            assert!(!has(s, 7), "telefonda: {on_phone}");
        }
        settled(&hub, &[&p, &q]);
        assert_eq!(versions(&hub), versions(&p.s));
        assert_eq!(versions(&hub), versions(&q.s));
    }
}

#[test]
fn an_edit_whose_answer_was_lost_is_not_pulled_below_what_the_computer_has() {
    let (hub, p) = joined(0..3);
    hub.sync_skew_for_test(5_000_000);
    p.s.sync_skew_for_test(5_000_000);
    p.s.like(&song(8)).unwrap();
    // Bilgisayar aldı, yanıt kayboldu; sonra saat düzeldi ve şarkı kaldırıldı.
    let req = p.s.sync_client_request(HOST, &ENV).unwrap().unwrap();
    ask(&p, &hub, &req).unwrap();
    hub.sync_skew_for_test(0);
    p.s.sync_skew_for_test(0);
    unlike(&p.s, 8);
    round(&p, &hub);
    later(&hub, &[&p], 6_000);
    round(&p, &hub);
    assert!(!has(&p.s, 8) && !has(&hub, 8));
    assert_eq!(versions(&hub), versions(&p.s));
}

#[test]
fn keeping_the_likes_does_not_bring_back_what_was_removed_yesterday() {
    let (hub, p) = joined(0..80);
    for n in 0..3 {
        unlike(&p.s, n);
    }
    round(&p, &hub);
    age_undo(&hub, DAY);
    for n in 10..70 {
        unlike(&p.s, n);
    }
    round(&p, &hub);
    assert_eq!(hub.sync_status(&p.dev).brake, 60);
    assert_eq!(brake_answer(&hub, &p.dev, false), 60);
    round(&p, &hub);
    for n in 0..3 {
        assert!(!has(&hub, n) && !has(&p.s, n), "dünkü silme geri geldi");
    }
    assert_eq!(likes(&hub).len(), 77);
    settled(&hub, &[&p]);
}

#[test]
fn undo_leaves_alone_what_was_changed_here_since() {
    let (hub, p) = joined(0..10);
    for n in 0..4 {
        unlike(&p.s, n);
    }
    round(&p, &hub);
    hub.like(&song(0)).unwrap();
    unlike(&hub, 0);
    hub.like(&song(1)).unwrap();
    assert_eq!(hub.sync_status(&p.dev).undoable, 2);
    assert_eq!(undo(&hub, &p.dev), 2);
    assert!(!has(&hub, 0), "kullanıcının kendi kaldırdığı döndü");
    assert!(has(&hub, 1) && has(&hub, 2) && has(&hub, 3));
}

#[test]
fn a_confirmed_mass_deletion_does_not_brake_the_next_single_one() {
    let (hub, p) = joined(0..80);
    for n in 0..60 {
        unlike(&p.s, n);
    }
    round(&p, &hub);
    assert_eq!(brake_answer(&hub, &p.dev, true), 60);
    unlike(&p.s, 70);
    round(&p, &hub);
    assert_eq!(hub.sync_status(&p.dev).brake, 0);
    assert!(!has(&hub, 70));
    // Onaysız silmeler yine birlikte sayılır.
    hub.like_new(&songs(100..160)).unwrap();
    round(&p, &hub);
    for n in 100..150 {
        unlike(&p.s, n);
    }
    round(&p, &hub);
    assert_eq!(hub.sync_status(&p.dev).brake, 50);
}

#[test]
fn a_song_edited_while_the_question_is_open_is_not_deleted() {
    for apply in [true, false] {
        let (hub, p) = joined(0..80);
        // Telefonun saati biraz ileri: silmenin damgası buradaki düzenlemeden büyük.
        p.s.sync_skew_for_test(300_000);
        for n in 0..60 {
            unlike(&p.s, n);
        }
        round(&p, &hub);
        assert_eq!(hub.sync_status(&p.dev).brake, 60);
        unlike(&hub, 5);
        hub.like(&song(5)).unwrap();
        // Araya giren turlar silmeyi yeniden yollar.
        round(&p, &hub);
        round(&p, &hub);
        assert_eq!(hub.sync_status(&p.dev).brake, 59);
        brake_answer(&hub, &p.dev, apply);
        round(&p, &hub);
        assert!(has(&hub, 5) && has(&p.s, 5), "soru açıkken beğenilen gitti");
        assert_eq!(likes(&hub).len(), if apply { 21 } else { 80 });
        settled(&hub, &[&p]);
    }
}

#[test]
fn waiting_records_are_applied_when_their_time_comes_and_the_warning_goes() {
    // Bilgisayarın ileri saatle yazdığı, bu telefonun hiç görmediği bir beğeni.
    let (hub, p) = joined(0..3);
    let q = pair(&hub, 2);
    round(&q, &hub);
    hub.sync_skew_for_test(5_000_000);
    hub.like(&song(7)).unwrap();
    round(&q, &hub);
    hub.sync_skew_for_test(0);
    round(&p, &hub);
    assert!(!has(&p.s, 7));
    assert!(p.s.sync_status(HOST).clock_warning);
    assert!(!p.s.sync_client_dirty(HOST));
    later(&hub, &[&p, &q], 4_500);
    assert!(p.s.sync_client_dirty(HOST), "zamanı gelen kayıt unutuldu");
    round(&p, &hub);
    assert!(has(&p.s, 7));
    assert!(!p.s.sync_status(HOST).clock_warning);
    assert!(!p.s.sync_client_dirty(HOST));
    settled(&hub, &[&p]);
}

#[test]
fn a_device_without_permission_is_not_shown_as_shared() {
    let (hub, p) = joined(0..3);
    assert!(hub.sync_status(&p.dev).on);
    hub.lan_set_device_edit(&p.dev, false).unwrap();
    hub.lan_set_device_sync(&p.dev, false).unwrap();
    assert!(!hub.sync_status(&p.dev).on);
}

#[test]
fn the_clock_warning_goes_when_the_sync_is_left() {
    let (hub, p) = joined(0..3);
    hub.sync_skew_for_test(5_000_000);
    hub.like(&song(7)).unwrap();
    hub.sync_skew_for_test(0);
    // Yeni tür gönderim damgayı korur; uyarı telefonda.
    p.s.conn()
        .execute("UPDATE sync_peer SET warning = 'clock'", [])
        .unwrap();
    assert!(p.s.sync_status(HOST).clock_warning);
    p.s.sync_client_off(HOST).unwrap();
    assert!(!p.s.sync_status(HOST).clock_warning);
}

#[test]
fn pairing_again_in_place_asks_instead_of_deleting() {
    let (hub, p) = joined(0..10);
    hub.lan_revoke_device(&p.dev).unwrap();
    for n in 0..5 {
        unlike(&hub, n);
    }
    let p = pair_store(&hub, p.s, 2);
    round(&p, &hub);
    assert_eq!(p.s.sync_status(HOST).ghosts, 5);
    assert_eq!(likes(&p.s).len(), 10, "sorulmadan silindi");
}

#[test]
fn a_folder_that_is_shared_now_brings_its_likes_without_an_edit() {
    let hub = computer();
    let file = local_file(&hub, false);
    hub.like(&file).unwrap();
    let p = pair(&hub, 1);
    round(&p, &hub);
    assert_eq!(likes(&p.s).len(), 0);
    hub.lan_set_root_published("root", true).unwrap();
    let seq = hub.sync_seq_for(&p.dev).unwrap();
    assert!(p.s.sync_client_behind(HOST, seq), "telefon haber almadı");
    round(&p, &hub);
    assert_eq!(likes(&p.s).len(), 1);
}

#[test]
fn the_search_library_hears_that_the_mirror_likes_are_gone() {
    let hub = computer();
    let p = pair(&hub, 1);
    p.s.conn()
        .execute(
            "INSERT INTO lan_mirror_likes (host_id, snapshot_id, position, entry_json)
             VALUES (?1, 1, 0, '{}')",
            [HOST],
        )
        .unwrap();
    let sql = "SELECT n FROM library_revision WHERE source = 'mirror'";
    let before = number(&p.s, sql);
    round(&p, &hub);
    assert_eq!(number(&p.s, "SELECT COUNT(*) FROM lan_mirror_likes"), 0);
    assert!(number(&p.s, sql) > before);
}

#[test]
fn an_impossible_time_of_the_computer_is_not_taken() {
    let (hub, p) = joined(0..3);
    let req = p.s.sync_client_request(HOST, &ENV).unwrap().unwrap();
    let mut resp = wire(&ask(&p, &hub, &req).unwrap().response);
    resp.server_now_ms = 1_000;
    p.s.sync_client_response(HOST, &req, &resp, &ENV).unwrap();
    assert!(number(&p.s, "SELECT abs(clock_offset_ms) FROM sync_self") < 5_000);
    // Telefonun kendi saati 1970'ten geri düşse de beğeni kaybolmaz.
    p.s.sync_skew_for_test(-wall_ms() - 10_000_000);
    p.s.like(&song(9)).unwrap();
    round(&p, &hub);
    round(&p, &hub);
    assert!(has(&hub, 9), "eksi damgalı beğeni düştü");
}

#[test]
fn an_old_phones_unlike_can_be_undone_on_the_computer() {
    let hub = computer();
    hub.like_new(&songs(0..3)).unwrap();
    let p = pair(&hub, 1);
    assert!(hub.sync_prepare().unwrap());
    let op = LibraryOp::LikeUnset {
        track: crate::OpTrackKey::Ytmusic { id: song(1).id },
    };
    let req = OpsRequest {
        device_id: &p.dev,
        client_id: None,
        acked_through: 0,
        ops: &[raw(1, &op)],
    };
    hub.apply_library_ops(&req, &ENV).unwrap();
    assert!(!has(&hub, 1));
    assert_eq!(hub.sync_status(&p.dev).undoable, 1);
    assert_eq!(undo(&hub, &p.dev), 1);
    assert!(has(&hub, 1));
}

fn on_disk(dir: &std::path::Path) -> (Store, std::path::PathBuf) {
    let path = dir.join("flowy.db");
    let s = Store::open(&path).unwrap();
    s.lan_host_state(HOST).unwrap();
    s.lan_add_device_with_perms(
        "dddddddd-dddd-4ddd-8ddd-dddddddddd01",
        "Telefon",
        &[1; 32],
        true,
        true,
        None,
    )
    .unwrap();
    (s, dir.join("flowy.db.esitleme-oncesi"))
}

#[cfg(windows)]
#[test]
fn a_backup_that_cannot_be_deleted_is_retried() {
    use std::os::windows::fs::OpenOptionsExt;
    let dir = tempfile::tempdir().unwrap();
    let (s, backup) = on_disk(dir.path());
    assert!(s.sync_prepare().unwrap());
    assert!(backup.exists());
    let held = std::fs::OpenOptions::new()
        .read(true)
        .share_mode(0)
        .open(&backup)
        .unwrap();
    // Geçmişin temizlenmesi yedek yüzünden başarısız olmaz.
    s.clear_history().unwrap();
    assert!(backup.exists());
    drop(held);
    s.sync_tidy().unwrap();
    assert!(!backup.exists(), "silinemeyen yedek unutuldu");
}

#[test]
fn the_backup_expires_without_a_pairing() {
    let dir = tempfile::tempdir().unwrap();
    let (s, backup) = on_disk(dir.path());
    assert!(s.sync_prepare().unwrap());
    s.lan_revoke_device("dddddddd-dddd-4ddd-8ddd-dddddddddd01")
        .unwrap();
    s.set("sync.backup_at", &(wall_ms() / 1000 - 31 * DAY))
        .unwrap();
    let _ = s.sync_prepare().unwrap();
    assert!(!backup.exists(), "süresi dolan yedek kaldı");
}

#[test]
fn backups_at_the_same_time_do_not_disturb_each_other() {
    let dir = tempfile::tempdir().unwrap();
    let (s, backup) = on_disk(dir.path());
    s.like_new(&songs(0..3000)).unwrap();
    for _ in 0..5 {
        let all: Vec<bool> = std::thread::scope(|t| {
            let running: Vec<_> = (0..4)
                .map(|_| {
                    let s = s.reopen().unwrap();
                    t.spawn(move || s.sync_backup(0))
                })
                .collect();
            running.into_iter().map(|h| h.join().unwrap()).collect()
        });
        assert!(all.iter().all(|ok| *ok), "{all:?}");
    }
    assert!(backup.exists());
    // Kopya sürerken temizlenen geçmiş hiçbir kopyada kalmaz.
    for _ in 0..5 {
        s.record_play(&song(1), 1).unwrap();
        std::thread::scope(|t| {
            let other = s.reopen().unwrap();
            t.spawn(move || other.sync_backup(0));
            s.clear_history().unwrap();
        });
        if backup.exists() {
            let c = rusqlite::Connection::open(&backup).unwrap();
            let n: i64 = c
                .query_row("SELECT COUNT(*) FROM plays", [], |r| r.get(0))
                .unwrap();
            assert_eq!(n, 0, "temizlenen geçmiş yedekte kaldı");
        }
    }
}

fn now_of(s: &Store) -> i64 {
    self_in(&s.conn()).unwrap().unwrap().now()
}

/// Soruları yanıtlar, zamanı en büyük damganın ötesine taşır ve kimsenin söyleyeceği kalmayana
/// kadar eşitler.
fn quiet(hub: &Store, phones: &[Phone], rng: &mut Rng) {
    for pass in 0..40 {
        let top = phones
            .iter()
            .map(|p| &p.s)
            .chain([hub])
            .map(|s| number(s, "SELECT coalesce(max(stamp), 0) FROM sync_record"))
            .max()
            .unwrap();
        let ahead = top - now_of(hub);
        if ahead > 0 {
            let ms = number(hub, "SELECT clock_offset_ms FROM sync_self");
            hub.sync_skew_for_test(ms + (ahead + 10) * 1000);
        }
        let mut busy = false;
        for p in phones {
            let c = round(p, hub);
            busy |= c.up + c.down > 0 || p.s.sync_client_dirty(HOST);
            let st = p.s.sync_status(HOST);
            if st.ghosts > 0 {
                busy = true;
                p.s.sync_answer_ghosts(HOST, st.ghosts_id, rng.below(2) == 0)
                    .unwrap();
            }
            if st.brake > 0 {
                busy = true;
                brake_answer(&p.s, HOST, rng.below(2) == 0);
            }
            if hub.sync_status(&p.dev).brake > 0 {
                busy = true;
                brake_answer(hub, &p.dev, rng.below(2) == 0);
            }
            busy |= st.clock_warning;
        }
        if !busy {
            return;
        }
        assert!(pass < 39, "sakinleşmiyor");
    }
}

fn same_everywhere(hub: &Store, phones: &[Phone], what: &str) {
    for p in phones {
        assert_eq!(likes(&p.s), likes(hub), "{what}");
        assert_eq!(versions(&p.s), versions(hub), "{what}");
    }
}

/// Saat adımları (ileri, geri, 10 dakikadan çok), fren, hayalet, bekleyenlerin zamanı, yarıda kalan
/// turlar ve yerinde yeniden eşleşme bir arada. Sakinleşince bütün cihazlar aynıdır ve ondan sonra
/// herhangi bir cihazda söylenen son söz, saat geri alınmış olsa da, her yerde geçerli kalır.
#[test]
fn clocks_questions_and_new_pairings_converge() {
    const SONGS: usize = 70;
    let mut edited_questions = [0; 2];
    for seed in 0..40u64 {
        let mut rng = Rng(0xD2_0000 + seed);
        let count = 1 + rng.below(3);
        let what = format!("tohum {seed}, {count} telefon");
        let hub = computer();
        hub.like_new(&songs(0..rng.below(SONGS))).unwrap();
        let mut phones: Vec<Phone> = (1..=count).map(|n| pair(&hub, n as u8)).collect();
        let mut next_dev = 10u8;
        for p in &phones {
            p.s.like_new(&songs(rng.below(20)..40)).unwrap();
        }
        let steps = [-90_000i64, -5_000, -900, 0, 0, 900, 5_000, 90_000];
        for _ in 0..90 {
            let at = rng.below(phones.len());
            let who = rng.below(2) == 0;
            let n = rng.below(SONGS - 3);
            match rng.below(17) {
                0..=3 => {
                    let s = if who { &hub } else { &phones[at].s };
                    if rng.below(2) == 0 {
                        s.like_new(&songs(n..n + 3)).unwrap();
                    } else {
                        unlike(s, n);
                    }
                }
                4 => {
                    let s = if who { &hub } else { &phones[at].s };
                    for n in 0..SONGS {
                        unlike(s, n);
                    }
                }
                5 => drop(
                    if who { &hub } else { &phones[at].s }
                        .like_new(&songs(0..SONGS))
                        .unwrap(),
                ),
                6 | 7 => hub.sync_skew_for_test(steps[rng.below(steps.len())] * 1000),
                8 => phones[at]
                    .s
                    .sync_skew_for_test(steps[rng.below(steps.len())] * 1000),
                9 => {
                    // Fren penceresi kapanır.
                    for s in [&hub, &phones[at].s] {
                        age_undo(s, 700);
                    }
                }
                10 => {
                    // Yanıt kayboldu.
                    let p = &phones[at];
                    let req = p.s.sync_client_request(HOST, &ENV).unwrap().unwrap();
                    ask(p, &hub, &req).unwrap();
                }
                11 => {
                    let p = &phones[at];
                    if who {
                        brake_answer(&hub, &p.dev, rng.below(2) == 0);
                        undo(&hub, &p.dev);
                    } else {
                        brake_answer(&p.s, HOST, rng.below(2) == 0);
                        let id = p.s.sync_status(HOST).ghosts_id;
                        p.s.sync_answer_ghosts(HOST, id, rng.below(2) == 0).unwrap();
                    }
                }
                // Saat düzeltilir, soru açıkken sorulan şarkı burada yeniden beğenilir, sonra eski
                // soruya "kaldır" denir: son söz beğenidir.
                13 => {
                    let p = &phones[at];
                    // Soru, yanlış saatle paylaşılmış sürümler üzerine açılır.
                    hub.sync_skew_for_test(steps[rng.below(steps.len())] * 1000);
                    p.s.like_new(&songs(0..SONGS)).unwrap();
                    round(p, &hub);
                    if who {
                        for n in 0..SONGS {
                            unlike(&p.s, n);
                        }
                    } else {
                        p.s.sync_client_off(HOST).unwrap();
                        for n in 0..5 {
                            unlike(&hub, n);
                        }
                    }
                    round(p, &hub);
                    let (s, peer) = if who {
                        (&hub, p.dev.as_str())
                    } else {
                        (&p.s, HOST)
                    };
                    let st = s.sync_status(peer);
                    let brake = st.brake > 0;
                    let asked = if brake {
                        s.sync_brake_tracks(peer).unwrap()
                    } else {
                        s.sync_ghosts(peer).unwrap()
                    };
                    let Some(t) = asked.get(rng.below(asked.len().max(1))) else {
                        continue;
                    };
                    edited_questions[usize::from(brake)] += 1;
                    hub.sync_skew_for_test(0);
                    s.unlike(&t.provider, &t.id).unwrap();
                    s.like(t).unwrap();
                    for _ in 0..2 {
                        round(p, &hub);
                    }
                    if brake {
                        s.sync_answer_brake(peer, st.brake_id, true).unwrap();
                    } else {
                        s.sync_answer_ghosts(peer, st.ghosts_id, false).unwrap();
                    }
                    round(p, &hub);
                    assert!(
                        s.is_liked(&t.provider, &t.id).unwrap(),
                        "{what}: soru açıkken beğenilen gitti (bilgisayarda: {who}, fren: {brake})"
                    );
                }
                12 if rng.below(4) == 0 => {
                    let p = phones.remove(at);
                    hub.lan_revoke_device(&p.dev).unwrap();
                    next_dev += 1;
                    phones.push(pair_store(&hub, p.s, next_dev));
                }
                _ => drop(round(&phones[at], &hub)),
            }
        }
        quiet(&hub, &phones, &mut rng);
        same_everywhere(&hub, &phones, &what);
        for s in phones.iter().map(|p| &p.s).chain([&hub]) {
            age_undo(s, 700);
        }
        // Saat düzeltilir (bütün damgalar ileride kalır): son söz yine hemen geçer ve kalır.
        hub.sync_skew_for_test(0);
        for p in &phones {
            round(p, &hub);
        }
        for turn in 0..=phones.len() {
            let n = turn * 7;
            let s = if turn == 0 { &hub } else { &phones[turn - 1].s };
            let liked = !has(s, n);
            if liked {
                s.like(&song(n)).unwrap();
            } else {
                unlike(s, n);
            }
            let all = |when: &str| {
                for _ in 0..2 {
                    for p in &phones {
                        round(p, &hub);
                    }
                }
                for s in phones.iter().map(|p| &p.s).chain([&hub]) {
                    assert_eq!(has(s, n), liked, "{what}, cihaz {turn}, {when}");
                }
            };
            all("hemen");
            for _ in 0..3 {
                let ms = number(&hub, "SELECT clock_offset_ms FROM sync_self");
                hub.sync_skew_for_test(ms + 100_000_000);
                all("zaman geçince");
            }
            hub.sync_skew_for_test(0);
        }
        quiet(&hub, &phones, &mut rng);
        same_everywhere(&hub, &phones, &what);
    }
    println!("soru açıkken düzenleme (hayalet, fren): {edited_questions:?}");
    assert!(
        edited_questions.iter().all(|n| *n >= 10),
        "{edited_questions:?}"
    );
}

/// Üç cihaz: kotası dolduğu için bilgisayarın saklamadığı bir silme, şarkıyı diriltmez.
#[test]
fn a_refused_tombstone_does_not_bring_the_song_back() {
    let (hub, a) = joined(0..3);
    let b = pair(&hub, 2);
    round(&b, &hub);
    hub.conn()
        .execute(
            "WITH RECURSIVE n(i) AS (SELECT 1 UNION ALL SELECT i + 1 FROM n WHERE i < ?1)
             INSERT INTO sync_record (kind, key, stamp, origin, deleted, seq, shared, by_peer)
             SELECT 'like', 'ytmusic:junk' || i, 1, 'x', 1, 0, 1, ?2 FROM n",
            rusqlite::params![MAX_FOREIGN, a.dev],
        )
        .unwrap();
    let rows = |s: &Store| number(s, "SELECT COUNT(*) FROM sync_record");
    let before = rows(&hub);
    // B şarkıyı beğenir ama uzakta; A beğenip kaldırır.
    b.s.like(&song(50)).unwrap();
    b.s.conn()
        .execute("UPDATE sync_record SET stamp = stamp - 100 WHERE seq >= (SELECT next_seq - 1 FROM sync_self)", [])
        .unwrap();
    a.s.like(&song(50)).unwrap();
    unlike(&a.s, 50);
    round(&a, &hub);
    assert_eq!(rows(&hub), before, "kota aşıldı");
    // Bilinen bir şarkının silinmesi kotaya takılmaz.
    unlike(&a.s, 1);
    round(&a, &hub);
    assert!(!has(&hub, 1));
    // B gelir; A'nın silmesi yine üstün gelir.
    round(&b, &hub);
    for _ in 0..2 {
        round(&a, &hub);
        round(&b, &hub);
    }
    for s in [&hub, &a.s, &b.s] {
        assert!(!has(s, 50));
    }
    // Başka bir telefonun kotası ayrıdır.
    let c = pair(&hub, 3);
    round(&c, &hub);
    c.s.like(&song(60)).unwrap();
    unlike(&c.s, 60);
    let before = rows(&hub);
    round(&c, &hub);
    assert_eq!(rows(&hub), before + 1);
    // Bakım ne gerçek silmeyi ne de öbür telefonun kayıtlarını bırakır: sınır eş başınadır.
    let of = |dev: &str| {
        hub.conn()
            .query_row(
                "SELECT COUNT(*) FROM sync_record WHERE by_peer = ?1",
                [dev],
                |r| r.get::<_, i64>(0),
            )
            .unwrap()
    };
    let (full, one) = (of(&a.dev), of(&c.dev));
    hub.sync_tidy().unwrap();
    assert_eq!((of(&a.dev), of(&c.dev)), (full, one));
    assert_eq!(one, 1);
    // Kaldırılmış cihazlarınkiler birlikte sınırlıdır.
    hub.lan_revoke_device(&a.dev).unwrap();
    hub.conn()
        .execute(
            "INSERT INTO sync_record (kind, key, stamp, deleted, by_peer)
             VALUES ('like', 'ytmusic:e1', 1, 1, 'eski'), ('like', 'ytmusic:e2', 1, 1, 'eski')",
            [],
        )
        .unwrap();
    hub.sync_tidy().unwrap();
    assert_eq!(of(&a.dev) + of("eski"), MAX_TOMBSTONES);
    assert_eq!(of(&c.dev), 1);
    assert_eq!(
        number(
            &hub,
            "SELECT deleted FROM sync_record WHERE key = 'ytmusic:song0000001'"
        ),
        1
    );
}

#[test]
fn likes_of_files_that_do_not_exist_are_limited() {
    let (hub, p) = joined(0..1);
    hub.conn()
        .execute(
            "WITH RECURSIVE n(i) AS (SELECT 1 UNION ALL SELECT i + 1 FROM n WHERE i < ?1)
             INSERT INTO sync_record
                 (kind, key, stamp, origin, deleted, seq, shared, held, by_peer)
             SELECT 'like', 'local:junk' || i, 1, 'x', 0, 0, 1, '{}', ?2 FROM n",
            rusqlite::params![MAX_HELD, p.dev],
        )
        .unwrap();
    let req = p.s.sync_client_request(HOST, &ENV).unwrap().unwrap();
    let mut body = req.body.clone();
    body.records = vec![serde_json::json!({
        "kind": "like", "key": format!("file:{HOST}:{FILE}"), "stamp": 5, "origin": FILE,
        "value": { "title": "Yok", "liked_at": 5 }
    })];
    let out = hub
        .sync_hub(&p.dev, HOST, &wire(&body), &ENV)
        .unwrap()
        .unwrap();
    assert_eq!(out.response.rejected[0].code, "quota");
    assert!(hub.sync_status(&p.dev).full);
    assert_eq!(
        number(
            &hub,
            "SELECT COUNT(*) FROM sync_record WHERE held IS NOT NULL"
        ),
        MAX_HELD
    );
}

#[test]
fn a_full_library_says_so_and_goes_on_when_there_is_room() {
    let (hub, p) = joined(0..1);
    hub.conn()
        .execute_batch(&format!(
            "UPDATE sync_self SET applying = 1;
             WITH RECURSIVE n(i) AS (SELECT 1 UNION ALL SELECT i + 1 FROM n WHERE i < {})
             INSERT INTO liked (provider, id, json, liked_at)
             SELECT 'local', 'x' || i, '{{}}', 1 FROM n;
             UPDATE sync_self SET applying = 0;",
            Store::MAX_MIRROR_LIKES - 1
        ))
        .unwrap();
    p.s.like(&song(5)).unwrap();
    round(&p, &hub);
    assert!(!has(&hub, 5));
    assert!(hub.sync_status(&p.dev).full && p.s.sync_status(HOST).full);
    // Sonraki sessiz turda da görünür.
    p.s.conn()
        .execute_batch(&format!(
            "UPDATE sync_self SET applying = 1;
             WITH RECURSIVE n(i) AS (SELECT 1 UNION ALL SELECT i + 1 FROM n WHERE i < {})
             INSERT INTO liked (provider, id, json, liked_at)
             SELECT 'local', 'x' || i, '{{}}', 1 FROM n;
             UPDATE sync_self SET applying = 0;",
            Store::MAX_MIRROR_LIKES - 2
        ))
        .unwrap();
    round(&p, &hub);
    assert!(p.s.sync_status(HOST).full);
    // Yer açılınca kendiliğinden tamamlanır.
    for s in [&hub, &p.s] {
        s.conn()
            .execute_batch("DELETE FROM liked WHERE provider = 'local' AND id IN ('x1', 'x2');")
            .unwrap();
    }
    round(&p, &hub);
    assert!(has(&hub, 5));
    assert!(!hub.sync_status(&p.dev).full && !p.s.sync_status(HOST).full);
}

#[test]
fn an_answer_covers_only_what_was_shown() {
    let (hub, p) = joined(0..80);
    for n in 0..60 {
        unlike(&p.s, n);
    }
    round(&p, &hub);
    let shown = hub.sync_status(&p.dev);
    for n in 60..65 {
        unlike(&p.s, n);
    }
    round(&p, &hub);
    assert_eq!(hub.sync_status(&p.dev).brake, 65);
    assert_eq!(
        hub.sync_answer_brake(&p.dev, shown.brake_id, true).unwrap(),
        60
    );
    assert_eq!(
        hub.sync_answer_brake(&p.dev, shown.brake_id, true).unwrap(),
        0
    );
    assert_eq!(hub.sync_status(&p.dev).brake, 5);
    assert_eq!(likes(&hub).len(), 20);
    // Geri alma da öyle: art arda iki dokunuş dünküleri geri getirmez.
    let (hub, p) = joined(0..20);
    for n in 0..5 {
        unlike(&p.s, n);
    }
    round(&p, &hub);
    age_undo(&hub, DAY);
    for n in 5..8 {
        unlike(&p.s, n);
    }
    round(&p, &hub);
    let shown = hub.sync_status(&p.dev);
    assert_eq!(shown.undoable, 3);
    for expected in [3, 0] {
        assert_eq!(
            hub.sync_undo_deletions(&p.dev, shown.undo_id).unwrap(),
            expected
        );
    }
    assert_eq!(likes(&hub).len(), 15);
}

/// Bilgisayarın ileri damgalı beğenisi beklerken telefonda kaldırılan şarkı, o zaman gelince dönmez.
#[test]
fn a_song_removed_while_a_later_record_waits_stays_removed() {
    let (hub, p) = joined(0..3);
    let q = pair(&hub, 2);
    round(&q, &hub);
    unlike(&q.s, 1);
    hub.sync_skew_for_test(5_000_000);
    hub.like(&song(9)).unwrap();
    unlike(&hub, 1);
    hub.like(&song(1)).unwrap();
    round(&q, &hub);
    hub.sync_skew_for_test(0);
    round(&p, &hub);
    assert!(p.s.sync_status(HOST).clock_warning);
    unlike(&p.s, 1);
    for _ in 0..2 {
        round(&p, &hub);
        round(&q, &hub);
    }
    assert!(!has(&hub, 1));
    later(&hub, &[&p, &q], 6_000);
    for _ in 0..2 {
        round(&p, &hub);
        round(&q, &hub);
    }
    for s in [&hub, &p.s, &q.s] {
        assert!(!has(s, 1) && has(s, 9));
    }
}

// ----- ikinci inceleme turu -----

/// Eşit damgada kazanan taraf rastgele kimliğe bağlı kalmasın.
fn with_uid(s: &Store, uid: &str) {
    assert!(s.sync_prepare().unwrap());
    s.conn()
        .execute("UPDATE sync_self SET device_uid = ?1", [uid])
        .unwrap();
}

const LOWEST: &str = "00000000-0000-4000-8000-000000000000";
const HIGHEST: &str = "ffffffff-ffff-4fff-8fff-ffffffffffff";

fn relike(s: &Store, n: usize) {
    unlike(s, n);
    s.like(&song(n)).unwrap();
}

/// Telefonun ağdan geldiği gibi yolladığı kayıtlar.
fn post(hub: &Store, p: &Phone, records: Vec<serde_json::Value>) -> SyncResponse {
    let mut body = p.s.sync_client_request(HOST, &ENV).unwrap().unwrap().body;
    body.records = records;
    hub.sync_hub(&p.dev, HOST, &wire(&body), &ENV)
        .unwrap()
        .unwrap()
        .response
}

fn file_like(stamp: i64, title: &str) -> serde_json::Value {
    serde_json::json!({
        "kind": "like", "key": format!("file:{HOST}:{FILE}"), "stamp": stamp, "origin": HIGHEST,
        "value": { "title": title, "liked_at": 5 }
    })
}

fn file_unlike(stamp: i64) -> serde_json::Value {
    serde_json::json!({
        "kind": "like", "key": format!("file:{HOST}:{FILE}"), "stamp": stamp, "origin": HIGHEST,
        "deleted": true
    })
}

fn foreign_tombstones(hub: &Store, dev: &str, n: i64, stamp: i64) {
    hub.conn()
        .execute(
            "WITH RECURSIVE n(i) AS (SELECT 1 UNION ALL SELECT i + 1 FROM n WHERE i < ?1)
             INSERT INTO sync_record (kind, key, stamp, origin, deleted, seq, shared, by_peer)
             SELECT 'like', 'ytmusic:junk' || i, ?3, 'x', 1, 0, 1, ?2 FROM n",
            rusqlite::params![n, dev, stamp],
        )
        .unwrap();
}

/// D1: saat düzeltilince geri çekilen damgalar düzenlemelerin sırasını bozmaz.
#[test]
fn the_later_edit_wins_after_the_clock_is_corrected() {
    for uid in [LOWEST, HIGHEST] {
        for phone_is_later in [false, true] {
            for both_still_wrong in [false, true] {
                let what = format!("{uid} {phone_is_later} {both_still_wrong}");
                let hub = computer();
                hub.like_new(&songs(0..3)).unwrap();
                let p = pair(&hub, 1);
                with_uid(&p.s, uid);
                hub.sync_skew_for_test(5_000_000);
                hub.like(&song(7)).unwrap();
                round(&p, &hub);
                let (first, last) = if phone_is_later {
                    (&hub, &p.s)
                } else {
                    (&p.s, &hub)
                };
                if both_still_wrong {
                    // İki düzenleme de yanlış saatle; düzeltme ikisinden sonra.
                    first.sync_skew_for_test(90_000_000);
                    last.sync_skew_for_test(90_300_000);
                } else {
                    hub.sync_skew_for_test(0);
                    p.s.sync_skew_for_test(0);
                }
                unlike(first, 7);
                relike(last, 7);
                hub.sync_skew_for_test(0);
                for _ in 0..3 {
                    round(&p, &hub);
                }
                assert!(has(&hub, 7) && has(&p.s, 7), "sonraki beğeni gitti: {what}");
                later(&hub, &[&p], 100_000);
                round(&p, &hub);
                assert!(has(&hub, 7) && has(&p.s, 7), "{what}");
                settled(&hub, &[&p]);
                assert_eq!(versions(&hub), versions(&p.s), "{what}");
            }
        }
    }
}

/// D3: soru açıkken yapılan düzenleme, damgası geri çekilip eskisine eşitlense de görülür.
#[test]
fn a_question_notices_an_edit_whose_stamp_was_pulled_back() {
    let (hub, p) = joined(0..3);
    hub.sync_skew_for_test(5_000_000);
    hub.like_new(&songs(100..160)).unwrap();
    round(&p, &hub);
    hub.sync_skew_for_test(0);
    relike(&hub, 100);
    for n in 100..160 {
        unlike(&p.s, n);
    }
    p.s.like(&song(100)).unwrap();
    unlike(&p.s, 100);
    round(&p, &hub);
    assert_eq!(hub.sync_status(&p.dev).brake, 60);
    relike(&hub, 100);
    round(&p, &hub);
    round(&p, &hub);
    assert_eq!(hub.sync_status(&p.dev).brake, 59);
    brake_answer(&hub, &p.dev, true);
    round(&p, &hub);
    assert!(
        has(&hub, 100) && has(&p.s, 100),
        "soru açıkken beğenilen gitti"
    );
    assert_eq!(likes(&hub).len(), 4);
    settled(&hub, &[&p]);
}

/// Aynı söz telefondaki soru için: bilgisayardaki silmenin damgası daha büyük olsa da.
#[test]
fn a_ghost_edited_while_the_question_is_open_stays() {
    let (hub, p) = joined(0..5);
    p.s.sync_client_off(HOST).unwrap();
    hub.sync_skew_for_test(300_000);
    unlike(&hub, 1);
    unlike(&hub, 2);
    hub.sync_skew_for_test(0);
    round(&p, &hub);
    assert_eq!(p.s.sync_status(HOST).ghosts, 2);
    relike(&p.s, 1);
    round(&p, &hub);
    let id = p.s.sync_status(HOST).ghosts_id;
    assert_eq!(p.s.sync_answer_ghosts(HOST, id, false).unwrap(), 1);
    round(&p, &hub);
    assert!(has(&p.s, 1) && has(&hub, 1), "soru açıkken beğenilen gitti");
    assert!(!has(&p.s, 2) && !has(&hub, 2));
    settled(&hub, &[&p]);
}

/// Hayalet sorusunun yanıtı da yalnız gösterilen küme içindir.
#[test]
fn a_ghost_answer_covers_only_what_was_shown() {
    let (hub, p) = joined(0..10);
    let again = |gone: usize| {
        p.s.sync_client_off(HOST).unwrap();
        unlike(&hub, gone);
        round(&p, &hub);
        p.s.sync_status(HOST)
    };
    let shown = again(1);
    assert_eq!(shown.ghosts, 1);
    let now = again(2);
    assert_eq!(now.ghosts, 2);
    for keep in [false, true] {
        assert_eq!(
            p.s.sync_answer_ghosts(HOST, shown.ghosts_id, keep).unwrap(),
            0
        );
    }
    assert!(
        has(&p.s, 1) && has(&p.s, 2),
        "gösterilmeyen küme yanıtlandı"
    );
    assert_eq!(
        p.s.sync_answer_ghosts(HOST, now.ghosts_id, false).unwrap(),
        2
    );
    assert!(!has(&p.s, 1) && !has(&p.s, 2));
}

/// D5: tek bir yer açılınca reddedilen beğeni yeniden istenir; dolu kaldıkça hiçbir şey taşınmaz.
#[test]
fn a_refused_like_comes_as_soon_as_one_place_is_free() {
    for freed_on_hub in [false, true] {
        let (hub, p) = joined(0..1);
        for s in [&hub, &p.s] {
            s.conn()
                .execute_batch(&format!(
                    "UPDATE sync_self SET applying = 1;
                     WITH RECURSIVE n(i) AS (SELECT 1 UNION ALL SELECT i + 1 FROM n WHERE i < {})
                     INSERT INTO liked (provider, id, json, liked_at)
                     SELECT 'local', 'x' || i, '{{}}', 1 FROM n;
                     UPDATE sync_self SET applying = 0;",
                    Store::MAX_MIRROR_LIKES - 2
                ))
                .unwrap();
        }
        // Birer yer var; iki taraf da kendi şarkısıyla doldurur.
        hub.like(&song(5)).unwrap();
        p.s.like(&song(6)).unwrap();
        round(&p, &hub);
        assert!(!has(&hub, 6) && !has(&p.s, 5));
        assert!(hub.sync_status(&p.dev).full && p.s.sync_status(HOST).full);
        for _ in 0..3 {
            let c = round(&p, &hub);
            assert_eq!((c.steps, c.up, c.down), (1, 0, 0), "doluyken istek döngüsü");
            assert!(!p.s.sync_client_dirty(HOST));
        }
        if freed_on_hub {
            unlike(&hub, 5);
            assert!(p.s.sync_client_behind(HOST, hub.sync_seq_for(&p.dev).unwrap()));
        } else {
            unlike(&p.s, 6);
            assert!(p.s.sync_client_dirty(HOST));
        }
        round(&p, &hub);
        let n = if freed_on_hub { 6 } else { 5 };
        assert!(has(&hub, n) && has(&p.s, n), "yer açıldı, beğeni gelmedi");
        assert!(!hub.sync_status(&p.dev).full && !p.s.sync_status(HOST).full);
        let c = round(&p, &hub);
        assert_eq!((c.steps, c.up, c.down), (1, 0, 0));
    }
}

/// D7: yakalama kurulmadan silinen bir şarkı burada yeniden beğenilip kaldırılırsa geri alma onu
/// diriltmez.
#[test]
fn an_undo_without_capture_does_not_revive_a_later_removal() {
    let hub = computer();
    hub.like_new(&songs(0..3)).unwrap();
    let p = pair(&hub, 1);
    let op = LibraryOp::LikeUnset {
        track: crate::OpTrackKey::Ytmusic { id: song(1).id },
    };
    hub.apply_library_ops(
        &OpsRequest {
            device_id: &p.dev,
            client_id: None,
            acked_through: 0,
            ops: &[raw(1, &op)],
        },
        &ENV,
    )
    .unwrap();
    assert!(!has(&hub, 1));
    relike(&hub, 1);
    unlike(&hub, 1);
    for prepared in [false, true] {
        assert_eq!(hub.sync_status(&p.dev).undoable, 0, "{prepared}");
        for id in number(&hub, "SELECT coalesce(max(id), 0) FROM sync_overwritten")..=1 {
            hub.sync_undo_deletions(&p.dev, id).unwrap();
        }
        assert!(!has(&hub, 1), "kullanıcının kendi kaldırdığı döndü");
        assert!(hub.sync_prepare().unwrap());
    }
}

/// G1: gösterilemeyen kayıt silmeye dönüşerek ya da büyüyerek kotayı aşamaz.
#[test]
fn a_held_like_cannot_get_around_the_limits() {
    let sum = |hub: &Store, dev: &str| {
        hub.conn()
            .query_row(
                "SELECT COUNT(*), coalesce(SUM(length(CAST(held AS BLOB))), 0)
                 FROM sync_record WHERE by_peer = ?1",
                [dev],
                |r| Ok((r.get::<_, i64>(0)?, r.get::<_, i64>(1)?)),
            )
            .unwrap()
    };
    // Satır: beğen, kaldır, yeni anahtarla yinele.
    let (hub, p) = joined(0..1);
    foreign_tombstones(&hub, &p.dev, MAX_TOMBSTONES - 1, 1);
    let key = |n: usize| format!("file:{HOST}:aaaaaaaa-aaaa-4aaa-8aaa-{n:012}");
    let mut refused = 0;
    for n in 0..5 {
        let mut like = file_like(10, "Yok");
        like["key"] = key(n).into();
        let mut gone = file_unlike(11);
        gone["key"] = key(n).into();
        refused += post(&hub, &p, vec![like]).rejected.len();
        refused += post(&hub, &p, vec![gone]).rejected.len();
    }
    assert_eq!(sum(&hub, &p.dev).0, MAX_TOMBSTONES, "satır kotası aşıldı");
    assert_eq!(refused, 8);
    // Kotası doluyken de bilinen bir kaydın silinmesi alınır.
    assert_eq!(
        number(
            &hub,
            "SELECT COUNT(*) FROM sync_record WHERE deleted = 1 AND key LIKE 'local:aaaaaaaa%'"
        ),
        1
    );

    // Bayt: küçük kayıt sonradan büyütülür.
    let (hub, p) = joined(0..1);
    assert!(
        post(&hub, &p, vec![file_like(10, "Yok")])
            .rejected
            .is_empty()
    );
    let (_, small) = sum(&hub, &p.dev);
    let room = MAX_HELD_BYTES - small;
    hub.conn()
        .execute(
            "INSERT INTO sync_record (kind, key, stamp, origin, deleted, seq, shared, held, by_peer)
             VALUES ('like', 'local:big', 1, 'x', 0, 0, 1, CAST(zeroblob(?1) AS TEXT), ?2)",
            rusqlite::params![room, p.dev],
        )
        .unwrap();
    assert_eq!(sum(&hub, &p.dev), (2, MAX_HELD_BYTES));
    let r = post(&hub, &p, vec![file_like(11, &"ş".repeat(200))]);
    assert_eq!(sum(&hub, &p.dev), (2, MAX_HELD_BYTES), "bayt kotası aşıldı");
    assert_eq!(r.rejected[0].code, "quota");
    // Aynı boyda ya da küçülen bir düzeltme geçer.
    assert!(
        post(&hub, &p, vec![file_like(12, "Var")])
            .rejected
            .is_empty()
    );
    assert!(post(&hub, &p, vec![file_like(13, "V")]).rejected.is_empty());
    assert_eq!(sum(&hub, &p.dev), (2, MAX_HELD_BYTES - 2));
    // Başka bir cihaz bu kaydı büyütürse kendi kotasından öder.
    let q = pair(&hub, 2);
    round(&q, &hub);
    let r = post(&hub, &q, vec![file_like(14, &"ş".repeat(200))]);
    assert!(r.rejected.is_empty());
    assert_eq!(sum(&hub, &p.dev), (1, room));
    assert_eq!(sum(&hub, &q.dev).0, 1);
}

/// G2: bir eşin başlattığı kaydı burada kullanıcı değiştirince o kayıt artık yabancı sayılmaz.
#[test]
fn a_local_removal_is_not_evicted_as_a_foreign_one() {
    let hub = computer();
    let file = local_file(&hub, false);
    let p = pair(&hub, 1);
    round(&p, &hub);
    let foreign = "SELECT COUNT(*) FROM sync_record WHERE by_peer IS NOT NULL";
    assert!(
        post(&hub, &p, vec![file_like(10, "Dosya")])
            .rejected
            .is_empty()
    );
    assert_eq!(number(&hub, foreign), 1);
    hub.like(&file).unwrap();
    hub.unlike(&file.provider, &file.id).unwrap();
    assert_eq!(number(&hub, foreign), 0, "yerel silme yabancı sayılıyor");
    // Eş aynı şarkıyı yeniden beğenip kaldırarak da onu yabancı yapamaz.
    let top = number(&hub, "SELECT max(stamp) FROM sync_record");
    assert!(
        post(&hub, &p, vec![file_like(top + 1, "Dosya")])
            .rejected
            .is_empty()
    );
    assert!(
        post(&hub, &p, vec![file_unlike(top + 2)])
            .rejected
            .is_empty()
    );
    assert_eq!(number(&hub, foreign), 0, "gerçek silme yabancıya çevrildi");
    foreign_tombstones(&hub, &p.dev, MAX_TOMBSTONES, top + 1_000);
    hub.sync_tidy().unwrap();
    let ours =
        format!("SELECT COUNT(*) FROM sync_record WHERE deleted = 1 AND key = 'local:{FILE}'");
    assert_eq!(number(&hub, &ours), 1, "gerçek silme kotadan dışarı itildi");
}
