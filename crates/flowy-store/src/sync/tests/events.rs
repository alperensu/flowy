//! Dinleme olayları: geçmiş, istatistik, temizleme, izin.

use std::collections::BTreeSet;
use std::sync::atomic::AtomicBool;

use serde_json::{Value, json};

use super::*;
use crate::{EndedReason, ListenArtist, ListenEvent, STATS_ENABLED_KEY};

const DAY: i64 = 86_400;

fn now() -> i64 {
    wall_ms() / 1000
}

fn listen_of(t: &Track, at_ms: i64) -> ListenEvent {
    let mut e = ListenEvent::from_track(t, 60_000, at_ms, EndedReason::Completed, 180);
    e.artists = vec![ListenArtist {
        id: Some("UC_sanatci-1".into()),
        name: "Sanatçı".into(),
    }];
    e
}

/// Bir şarkı dinlendi: uygulama ikisini de yazar.
fn heard(s: &Store, n: usize, at: i64) {
    s.record_play(&song(n), at).unwrap();
    assert!(s.record_listen(listen_of(&song(n), at * 1000 + 7)).unwrap());
}

fn allow(p: &Phone, hub: &Store) {
    assert!(hub.lan_set_device_sync(&p.dev, true).unwrap());
    assert!(p.s.lan_set_host_sync(HOST, true).unwrap());
}

/// İzni açık, ilk turu bitmiş bir çift.
fn sharing(hub: &Store, n: u8) -> Phone {
    let p = pair(hub, n);
    allow(&p, hub);
    round(&p, hub);
    p
}

type Seen = BTreeSet<(String, String, i64)>;

fn rows(s: &Store, sql: &str) -> Seen {
    s.conn()
        .prepare(sql)
        .unwrap()
        .query_map([], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)))
        .unwrap()
        .collect::<Result<_, _>>()
        .unwrap()
}

fn plays(s: &Store) -> Seen {
    rows(s, "SELECT provider, id, at FROM plays")
}

fn listens(s: &Store) -> Seen {
    rows(
        s,
        "SELECT provider, track_id, started_at FROM listen_events",
    )
}

fn same(hub: &Store, phones: &[&Phone], what: &str) {
    for p in phones {
        assert_eq!(plays(&p.s), plays(hub), "{what}: geçmiş");
        assert_eq!(listens(&p.s), listens(hub), "{what}: istatistik");
    }
}

fn hub_seq(hub: &Store, p: &Phone) -> i64 {
    hub.sync_events_seq_for(&p.dev).unwrap()
}

/// Sakinleşti: yeni tur hiçbir olay taşımaz, iki taraf da bekleyen görmez.
fn quiet(hub: &Store, phones: &[&Phone]) {
    for p in phones {
        round(p, hub);
        assert!(!p.s.sync_events_dirty(HOST), "gönderilecek kaldı");
        assert!(
            !p.s.sync_events_behind(HOST, hub_seq(hub, p)),
            "okunacak kaldı"
        );
        let req = p.s.sync_client_request(HOST, &ENV).unwrap().unwrap();
        assert!(req.body.streams.iter().all(|s| s.events.is_empty()));
        let out = ask(p, hub, &req).unwrap();
        assert!(out.response.streams.iter().all(|s| s.events.is_empty()));
        let step =
            p.s.sync_client_response(HOST, &req, &wire(&out.response), &ENV)
                .unwrap();
        assert!(!step.again && !step.history && !out.summary.history_changed);
        assert_eq!(p.s.sync_status(HOST).events.waiting, 0);
    }
}

/// Elle kurulmuş bir akış isteği.
fn post(hub: &Store, p: &Phone, name: &str, mark: i64, events: Vec<Value>) -> StreamAnswer {
    let mut body = p.s.sync_client_request(HOST, &ENV).unwrap().unwrap().body;
    body.streams = vec![StreamAsk {
        name: name.into(),
        mark,
        events,
        ..Default::default()
    }];
    let out = hub.sync_hub(&p.dev, HOST, &wire(&body), &ENV).unwrap();
    out.unwrap().response.streams.remove(0)
}

fn play_event(n: usize, at: i64, added: i64) -> Value {
    json!({"key": format!("yt:{}", song(n).id), "at": at, "added": added,
           "value": {"title": "Uzak"}})
}

fn listen_event(n: usize, at_ms: i64, added: i64) -> Value {
    json!({"key": format!("yt:{}", song(n).id), "at": at_ms, "added": added,
           "value": {"title": "Uzak", "listened_ms": 60_000, "reason": "completed", "offset": 180}})
}

#[test]
fn history_and_statistics_join_both_ways_and_count_once() {
    let hub = computer();
    let t = now();
    for n in 0..5 {
        heard(&hub, n, t - 100 - n as i64);
    }
    let (a, b) = (pair(&hub, 1), pair(&hub, 2));
    for n in 5..8 {
        heard(&a.s, n, t - 200 - n as i64);
    }
    // İki tarafta da var olan aynı olay.
    heard(&a.s, 0, t - 100);
    allow(&a, &hub);
    allow(&b, &hub);
    for _ in 0..2 {
        round(&a, &hub);
        round(&b, &hub);
    }
    assert_eq!(plays(&hub).len(), 8);
    assert_eq!(listens(&hub).len(), 8);
    same(&hub, &[&a, &b], "ilk");
    quiet(&hub, &[&a, &b]);
    // Satırlar iki kez yazılmadı, değerler geldi.
    for s in [&hub, &a.s, &b.s] {
        assert_eq!(number(s, "SELECT COUNT(*) FROM plays"), 8);
        assert_eq!(number(s, "SELECT COUNT(*) FROM scrobble_queue"), 0);
        assert_eq!(number(s, "SELECT COUNT(*) FROM listen_artist_first"), 1);
        assert_eq!(
            number(
                s,
                "SELECT COUNT(*) FROM listen_events WHERE counted = 1 AND listened_ms = 60000
                   AND utc_offset_min = 180 AND ended_reason = 'completed'
                   AND artists_json LIKE '%UC_sanatci-1%'"
            ),
            8
        );
        assert_eq!(s.recent_plays(1).unwrap()[0].0.title, "Şarkı 0");
    }
    // Sonraki dinleme öbür telefona da ulaşır.
    heard(&b.s, 9, t);
    assert!(b.s.sync_events_dirty(HOST));
    round(&b, &hub);
    assert!(a.s.sync_events_behind(HOST, hub_seq(&hub, &a)));
    round(&a, &hub);
    assert_eq!(plays(&a.s).len(), 9);
    quiet(&hub, &[&a, &b]);
}

#[test]
fn nothing_moves_without_both_permissions() {
    let hub = computer();
    heard(&hub, 1, now() - 50);
    let p = pair(&hub, 1);
    heard(&p.s, 2, now() - 60);
    p.s.clear_listen_events().unwrap();
    heard(&p.s, 7, now() - 40);
    p.s.conn()
        .execute("DELETE FROM plays WHERE id != ?1", [song(7).id])
        .unwrap();
    for (on_hub, on_phone) in [(false, false), (true, false), (false, true)] {
        hub.lan_set_device_sync(&p.dev, on_hub).unwrap();
        p.s.lan_set_host_sync(HOST, on_phone).unwrap();
        // Daha hiç yanıt yokken de tele hiçbir dinleme yazılmaz.
        let first = p.s.sync_client_request(HOST, &ENV).unwrap().unwrap();
        assert!(no_history(&first.body));
        assert_eq!(first.body.streams.is_empty(), !on_phone);
        round(&p, &hub);
        let req = p.s.sync_client_request(HOST, &ENV).unwrap().unwrap();
        if on_phone {
            // İzin bilgisayarda kapalıysa telefon ilk yanıttan sonra yalnız sorar.
            assert!(req.body.streams.iter().all(|s| s.events.is_empty()));
            assert!(p.s.sync_status(HOST).events.refused);
        } else {
            assert!(req.body.streams.is_empty());
        }
        let out = ask(&p, &hub, &req).unwrap();
        assert!(out.response.streams.iter().all(|s| s.off && s.last == -1));
        assert_eq!((plays(&hub).len(), plays(&p.s).len()), (1, 1));
        assert_eq!((listens(&hub).len(), listens(&p.s).len()), (1, 1));
        assert_eq!(hub.sync_events_seq_for(&p.dev).is_some(), on_hub);
        assert!(!p.s.sync_events_dirty(HOST));
    }
    // Beğeniler bu izne bağlı değildir.
    p.s.like(&song(3)).unwrap();
    round(&p, &hub);
    assert!(has(&hub, 3));
    hub.lan_set_device_sync(&p.dev, true).unwrap();
    assert!(p.s.sync_events_behind(HOST, hub_seq(&hub, &p)));
    round(&p, &hub);
    same(&hub, &[&p], "izin açıldı");
    quiet(&hub, &[&p]);
}

/// "Evet" yalnız o tur için geçerlidir; kapanınca hiçbir yeni parti gitmez, açılınca eksiksiz sürer.
#[test]
fn a_yes_of_the_computer_is_asked_anew_every_round() {
    let hub = computer();
    let p = sharing(&hub, 1);
    // Telefon uzaktayken bilgisayar kapattı: kimse haber vermedi.
    hub.lan_set_device_sync(&p.dev, false).unwrap();
    heard(&p.s, 1, now() - 5);
    p.s.sync_events_unsure(HOST).unwrap();
    assert!(no_history(
        &p.s.sync_client_request(HOST, &ENV).unwrap().unwrap().body
    ));
    assert!(
        p.s.sync_events_dirty(HOST),
        "yarıda kalan tur yeniden denenir"
    );
    round(&p, &hub);
    assert_eq!(plays(&hub).len(), 0);
    hub.lan_set_device_sync(&p.dev, true).unwrap();
    assert!(p.s.sync_events_behind(HOST, hub_seq(&hub, &p)));
    round(&p, &hub);
    same(&hub, &[&p], "yeniden açıldı");
    // İstek yoldayken "kapandı" haberi geldi: eski yanıt yeni bir gönderim başlatmaz.
    heard(&p.s, 2, now() - 4);
    let req = p.s.sync_client_request(HOST, &ENV).unwrap().unwrap();
    assert!(!no_history(&req.body));
    let out = ask(&p, &hub, &req).unwrap();
    hub.lan_set_device_sync(&p.dev, false).unwrap();
    p.s.sync_events_off(HOST).unwrap();
    heard(&p.s, 3, now() - 3);
    let step =
        p.s.sync_client_response(HOST, &req, &wire(&out.response), &ENV)
            .unwrap();
    assert!(!step.again);
    let next = p.s.sync_client_request(HOST, &ENV).unwrap().unwrap();
    assert!(no_history(&next.body));
    assert!(p.s.sync_status(HOST).events.refused);
    assert!(!p.s.sync_events_dirty(HOST));
    hub.lan_set_device_sync(&p.dev, true).unwrap();
    round(&p, &hub);
    assert_eq!(plays(&hub).len(), 3);
    same(&hub, &[&p], "kaldığı yerden");
    quiet(&hub, &[&p]);
}

#[test]
fn a_new_pairing_with_the_same_computer_asks_again() {
    let hub = computer();
    let p = sharing(&hub, 1);
    assert_eq!(p.s.lan_host_history(HOST).unwrap(), (true, true));
    let mut host = p.s.lan_host(HOST).unwrap().unwrap();
    // Aynı eşleşmenin yeniden yazılması izne dokunmaz.
    p.s.lan_host_put(&host).unwrap();
    assert_eq!(p.s.lan_host_history(HOST).unwrap(), (true, true));
    host.device_id = "yeni-esleşme".into();
    p.s.lan_host_put(&host).unwrap();
    assert_eq!(p.s.lan_host_history(HOST).unwrap(), (false, false));
}

/// 1000 silme, hepsi 10.000 satırın paylaştığı tek saniyede: satırlar bir kez özetlenir.
#[test]
fn many_removals_of_one_second_stay_cheap() {
    let hub = computer();
    let p = sharing(&hub, 1);
    let t = now() - 100;
    hub.conn()
        .execute(
            "INSERT INTO plays (provider, id, json, at)
             WITH RECURSIVE n(i) AS (SELECT 0 UNION ALL SELECT i + 1 FROM n WHERE i < 9999)
             SELECT 'ytmusic', printf('song%07d', i), '{}', ?1 FROM n",
            [t],
        )
        .unwrap();
    let notice = |uid: String| json!({"uid": uid, "at": t, "added": t});
    let real = super::super::events::uid_for_test(&format!("yt:{}", song(5).id), t);
    let mut all: Vec<Value> = (0..MAX_SYNC_EVENTS - 2)
        .map(|n| notice(format!("{n:064x}")))
        .collect();
    all.extend([notice(real.clone()), notice(real)]);
    let at = std::time::Instant::now();
    post(&hub, &p, "plays", 0, all);
    // Satır başına bir özet milisaniyelerdir; bildirim başına özet dakikalar sürerdi.
    assert!(at.elapsed().as_secs() < 10, "{:?}", at.elapsed());
    assert_eq!(plays(&hub).len(), 9_999);
}

/// İleride bir çizgi başka telefonun yeni dinlemesini yutmaz.
#[test]
fn a_clear_line_ahead_of_time_is_pulled_back() {
    for ahead in [5, 1_000] {
        let hub = computer();
        let (a, b) = (sharing(&hub, 1), sharing(&hub, 2));
        let t = now();
        post(&hub, &a, "plays", t + ahead, Vec::new());
        let mark = number(&hub, "SELECT mark FROM sync_clear WHERE stream = 'plays'");
        assert!((t..=now()).contains(&mark), "{ahead}: {}", mark - t);
        super::regress::later(&hub, &[&a, &b], 2);
        b.s.record_play(&song(1), t).unwrap();
        round(&b, &hub);
        assert_eq!(plays(&hub).len(), 1, "{ahead}");
    }
}

fn remove(s: &Store, n: usize) {
    let seq = number(
        s,
        &format!("SELECT seq FROM plays WHERE id = '{}'", song(n).id),
    );
    s.remove_play(seq).unwrap();
}

/// "Burada kalsın" kalıcıdır: yanıtı kaybolan parti ertesi gün, sayaç sıfırken yeniden gelse de.
#[test]
fn a_removal_that_was_declined_never_comes_back() {
    let hub = computer();
    let (a, b) = (sharing(&hub, 1), sharing(&hub, 2));
    let t = now() - 1000;
    for n in 0..80 {
        hub.record_play(&song(n), t + n as i64).unwrap();
    }
    for p in [&a, &b] {
        round(p, &hub);
    }
    let next_day = || {
        hub.conn()
            .execute("UPDATE sync_stream SET erased_at = erased_at - 200000", [])
            .unwrap();
    };
    for n in 0..31 {
        remove(&a.s, n);
    }
    round(&a, &hub);
    for n in 31..61 {
        remove(&a.s, n);
    }
    // İstek ulaştı, yanıtı kayboldu.
    let req = a.s.sync_client_request(HOST, &ENV).unwrap().unwrap();
    ask(&a, &hub, &req).unwrap();
    let asked = hub.sync_status(&a.dev).events;
    assert_eq!((plays(&hub).len(), asked.erase), (49, 30));
    // Soru dururken de sorulmadan uygulanmaz.
    next_day();
    ask(&a, &hub, &req).unwrap();
    let st = hub.sync_status(&a.dev).events;
    assert_eq!(
        (plays(&hub).len(), st.erase, st.erase_id),
        (49, 30, asked.erase_id)
    );
    assert_eq!(
        hub.sync_answer_erase(&a.dev, st.erase_id, false).unwrap(),
        30
    );
    next_day();
    ask(&a, &hub, &req).unwrap();
    round(&a, &hub);
    assert_eq!(plays(&hub).len(), 49);
    // Bakımdan ve telefonun baştan başlamasından sonra da; başka bir telefon silse de.
    hub.sync_tidy().unwrap();
    next_day();
    a.s.conn().execute("DELETE FROM sync_stream", []).unwrap();
    round(&a, &hub);
    remove(&b.s, 40);
    round(&b, &hub);
    let st = hub.sync_status(&a.dev).events;
    assert_eq!((plays(&hub).len(), st.erase), (49, 0));
    // Yeni bir silme yine işler; burada silinen satırın notu bakımda gider.
    remove(&a.s, 70);
    round(&a, &hub);
    assert_eq!(plays(&hub).len(), 48);
    let kept = || number(&hub, "SELECT COUNT(*) FROM sync_kept");
    assert_eq!(kept(), 30);
    remove(&hub, 41);
    hub.sync_tidy().unwrap();
    assert_eq!(kept(), 29);
}

/// Yanıtlanmadan düşen silme sorusu "Burada kalsın" sayılır: izin kapatılıp açılınca ya da cihaz
/// kaldırılıp yeniden eşleşince satırlar sorulmadan silinmez.
#[test]
fn a_removal_question_that_was_dropped_is_never_applied_unasked() {
    for new_pairing in [false, true] {
        let hub = computer();
        let mut p = sharing(&hub, 1);
        let t = now() - 1000;
        for n in 0..80 {
            hub.record_play(&song(n), t + n as i64).unwrap();
        }
        round(&p, &hub);
        for n in 0..31 {
            remove(&p.s, n);
        }
        round(&p, &hub);
        for n in 31..61 {
            remove(&p.s, n);
        }
        round(&p, &hub);
        let st = hub.sync_status(&p.dev).events;
        assert_eq!((plays(&hub).len(), st.erase), (49, 30));
        if new_pairing {
            hub.lan_revoke_device(&p.dev).unwrap();
            p = pair_store(&hub, p.s, 9);
            allow(&p, &hub);
        } else {
            hub.lan_set_device_sync(&p.dev, false).unwrap();
            hub.lan_set_device_sync(&p.dev, true).unwrap();
            // Telefon her şeyi baştan gönderse de.
            hub.conn()
                .execute("UPDATE sync_stream SET erased = 0", [])
                .unwrap();
            p.s.conn().execute("DELETE FROM sync_stream", []).unwrap();
        }
        round(&p, &hub);
        round(&p, &hub);
        let st = hub.sync_status(&p.dev).events;
        assert_eq!((plays(&hub).len(), st.erase), (49, 0), "{new_pairing}");
    }
}

/// Bildirim sınırı doluyken uygulanan bir silme de bildirimini bırakır; en eskisi unutulur.
#[test]
fn a_removal_leaves_its_notice_when_the_quota_is_full() {
    let hub = computer();
    let (a, b) = (sharing(&hub, 1), sharing(&hub, 2));
    let t = now() - 100;
    hub.record_play(&song(1), t).unwrap();
    for p in [&a, &b] {
        round(p, &hub);
    }
    hub.conn()
        .execute(
            "INSERT INTO sync_event (stream, uid, at, added, deleted, from_peer)
             WITH RECURSIVE n(i) AS (SELECT 0 UNION ALL SELECT i + 1 FROM n WHERE i < 9999)
             SELECT 'plays', printf('%064x', i), i, ?1, 1, ?2 FROM n",
            rusqlite::params![t, a.dev],
        )
        .unwrap();
    remove(&a.s, 1);
    round(&a, &hub);
    assert_eq!(plays(&hub).len(), 0);
    let count = |uid: &str| {
        number(
            &hub,
            &format!("SELECT COUNT(*) FROM sync_event WHERE uid GLOB '{uid}'"),
        )
    };
    assert_eq!((count("*"), count(&format!("{:064x}", 0))), (10_000, 0));
    // Uzakta kalmış telefon baştan gönderir: silinen geri gelmez, onda da silinir.
    post(&hub, &b, "plays", 0, vec![play_event(1, t, t)]);
    assert_eq!(plays(&hub).len(), 0);
}

#[test]
fn an_id_shown_as_a_title_is_cleaned() {
    let hub = computer();
    let p = sharing(&hub, 1);
    let t = now();
    let event = |at: i64| {
        json!({"key": "x:spotify:ab\u{202e}cd", "at": at, "added": t,
               "value": {"title": "", "listened_ms": 60_000}})
    };
    post(&hub, &p, "plays", 0, vec![event(t)]);
    post(&hub, &p, "listens", 0, vec![event(t * 1000)]);
    assert_eq!(hub.recent_plays(1).unwrap()[0].0.title, "abcd");
    assert_eq!(
        number(
            &hub,
            "SELECT COUNT(*) FROM listen_events WHERE title = 'abcd'"
        ),
        1
    );
}

#[test]
fn turning_it_off_during_a_transfer_stops_at_once() {
    let hub = computer();
    let t = now();
    for n in 0..1500 {
        hub.record_play(&song(n), t - n as i64).unwrap();
    }
    let p = pair(&hub, 1);
    round(&p, &hub);
    allow(&p, &hub);
    // Bir sayfa geldi.
    let step = |p: &Phone| {
        let req = p.s.sync_client_request(HOST, &ENV).unwrap().unwrap();
        let out = ask(p, &hub, &req).unwrap();
        (req, wire(&out.response))
    };
    let (req, resp) = step(&p);
    p.s.sync_client_response(HOST, &req, &resp, &ENV).unwrap();
    let first = plays(&p.s).len();
    assert!(first > 0 && first <= MAX_SYNC_EVENTS && first < 1500);
    // Önce en yeniler.
    assert!(
        plays(&p.s)
            .iter()
            .all(|(_, _, at)| *at > t - 1 - first as i64)
    );
    // Telefon yanıt yoldayken kapattı: gelen sayfa yazılmaz.
    let (req, resp) = step(&p);
    assert!(resp.streams.iter().any(|s| !s.events.is_empty()));
    p.s.lan_set_host_sync(HOST, false).unwrap();
    p.s.sync_client_response(HOST, &req, &resp, &ENV).unwrap();
    assert_eq!(plays(&p.s).len(), first);
    // İstek yoldayken bilgisayar kapattı.
    p.s.lan_set_host_sync(HOST, true).unwrap();
    heard(&p.s, 2000, t);
    let req = p.s.sync_client_request(HOST, &ENV).unwrap().unwrap();
    assert!(req.body.streams.iter().any(|s| !s.events.is_empty()));
    hub.lan_set_device_sync(&p.dev, false).unwrap();
    let out = ask(&p, &hub, &req).unwrap();
    assert!(
        out.response
            .streams
            .iter()
            .all(|s| s.off && s.events.is_empty())
    );
    assert_eq!(plays(&hub).len(), 1500);
    p.s.sync_client_response(HOST, &req, &wire(&out.response), &ENV)
        .unwrap();
    round(&p, &hub);
    assert_eq!(plays(&p.s).len(), first + 1);
    // Yeniden açılınca kaldığı yerden.
    hub.lan_set_device_sync(&p.dev, true).unwrap();
    round(&p, &hub);
    same(&hub, &[&p], "devam");
    assert_eq!(plays(&hub).len(), 1501);
    quiet(&hub, &[&p]);
}

#[test]
fn files_keep_one_identity_on_every_device() {
    let hub = computer();
    let (a, b) = (sharing(&hub, 1), sharing(&hub, 2));
    let file = |provider: &str, id: &str| Track {
        provider: provider.into(),
        id: id.into(),
        title: "Kendi dosyam".into(),
        ..song(1)
    };
    let t = now() - 100;
    // Bilgisayarın dosyası telefonda, telefonun dosyası telefonda çalındı.
    let of_hub = file("lan", &crate::lan::lan_track_id(HOST, FILE));
    a.s.record_play(&of_hub, t).unwrap();
    let own = "bbbbbbbb-bbbb-4bbb-8bbb-bbbbbbbbbbbb";
    a.s.record_listen(listen_of(&file("local", own), t * 1000))
        .unwrap();
    for _ in 0..2 {
        round(&a, &hub);
        round(&b, &hub);
    }
    assert!(plays(&hub).contains(&("local".into(), FILE.into(), t)));
    assert_eq!(plays(&b.s), plays(&a.s));
    let uid: String =
        a.s.conn()
            .query_row("SELECT device_uid FROM sync_self", [], |r| r.get(0))
            .unwrap();
    let elsewhere = ("lan".to_string(), format!("{uid}_{own}"), t * 1000);
    assert!(listens(&hub).contains(&elsewhere) && listens(&b.s).contains(&elsewhere));
    assert_eq!(listens(&a.s).len(), 1);
    // Baştan okuma dosyayı ikinci bir kimlikle geri getirmez.
    a.s.conn().execute("DELETE FROM sync_stream", []).unwrap();
    hub.conn().execute("DELETE FROM sync_stream", []).unwrap();
    round(&a, &hub);
    assert_eq!((listens(&a.s).len(), plays(&a.s).len()), (1, 1));
}

#[test]
fn a_lost_answer_and_a_restored_backup_lose_nothing() {
    let hub = computer();
    let p = sharing(&hub, 1);
    let t = now();
    heard(&p.s, 1, t - 10);
    heard(&hub, 2, t - 20);
    // Bilgisayar aldı, yanıt kayboldu.
    let req = p.s.sync_client_request(HOST, &ENV).unwrap().unwrap();
    ask(&p, &hub, &req).unwrap();
    round(&p, &hub);
    same(&hub, &[&p], "yanıt kaybı");
    quiet(&hub, &[&p]);
    // Bilgisayarda eski bir yedek açıldı: olaylar ve imleçler geride.
    hub.conn()
        .execute_batch(
            "DELETE FROM plays; DELETE FROM listen_events; DELETE FROM sync_event;
             UPDATE sync_stream SET pushed = 0, pulled = 0;",
        )
        .unwrap();
    round(&p, &hub);
    assert_eq!(plays(&hub).len(), 2);
    same(&hub, &[&p], "yedekten dönüş");
    quiet(&hub, &[&p]);
}

#[test]
fn hostile_events_change_nothing() {
    let hub = computer();
    let p = sharing(&hub, 1);
    let t = now();
    let before = |hub: &Store| (plays(hub).len(), listens(hub).len());
    let big = "x".repeat(9_000);
    let bad = [
        json!(null),
        json!({"key": "yt:song0000001", "at": f64::NAN, "added": t, "value": {"title": "x"}}),
        json!({"key": "yt:song0000001", "at": 1e300, "added": t, "value": {"title": "x"}}),
        json!({"key": "yt:song0000001", "at": -5, "added": t, "value": {"title": "x"}}),
        json!({"key": "yt:song0000001", "at": t, "added": -1, "value": {"title": "x"}}),
        json!({"key": "yt:song0000001", "at": i64::MAX, "added": t, "value": {"title": "x"}}),
        json!({"key": "yt:kisa", "at": t, "added": t, "value": {"title": "x"}}),
        json!({"key": "yt:song0000001", "at": t, "added": t, "value": {"title": big}}),
        json!({"key": "yt:song0000001", "at": t, "added": t}),
        json!({"key": "file:x:../../y", "at": t, "added": t, "value": {"title": "x"}}),
        json!({"key": "x:local:42", "at": t, "added": t, "value": {"title": "x"}}),
        json!({"key": "x:Kötü Ad:42", "at": t, "added": t, "value": {"title": "x"}}),
        json!({"key": "x:spotify:a\nb", "at": t, "added": t, "value": {"title": "x"}}),
        json!({"uid": "ABC", "at": t, "added": t}),
        json!({"key": "yt:song0000001", "at": t, "added": t,
               "value": {"title": "x", "artists": vec![json!({"name": "a"}); 65]}}),
        json!({"key": "yt:song0000001", "at": t, "added": t,
               "value": {"title": "x", "duration_ms": -3}}),
    ];
    for e in &bad {
        for stream in ["plays", "listens"] {
            let a = post(&hub, &p, stream, 0, vec![e.clone()]);
            assert!(!a.skewed && !a.reset, "{e}");
        }
        assert_eq!(before(&hub), (0, 0), "{e}");
    }
    // Bozuk biri öbürlerini düşürmez; metinler kısalır, biçimsiz kimlik atılır.
    let mut good = play_event(1, t, t);
    good["value"] = json!({"title": "a".repeat(900), "artists": [
        {"id": "https://kotu.example/x y", "name": "\u{202e}Ad"}], "album": "Albüm"});
    post(&hub, &p, "plays", 0, vec![bad[0].clone(), good]);
    let (track, _) = hub.recent_plays(1).unwrap().remove(0);
    assert_eq!(track.title.chars().count(), 200);
    assert_eq!(track.artists[0].id, None);
    assert!(!track.artists[0].name.contains('\u{202e}'));
    // İstatistik: kısa, 5 yıldan eski, aşırı süre.
    let ms = t * 1000;
    let mut short = listen_event(2, ms, t);
    short["value"]["listened_ms"] = json!(10);
    let mut long = listen_event(3, ms, t);
    long["value"]["listened_ms"] = json!(u64::MAX);
    long["value"]["offset"] = json!(i32::MAX);
    let old = listen_event(4, ms - crate::RETENTION_MS - 60_000, t);
    post(&hub, &p, "listens", 0, vec![short, long, old]);
    assert_eq!(listens(&hub).len(), 1);
    assert_eq!(
        number(
            &hub,
            "SELECT listened_ms + utc_offset_min FROM listen_events"
        ),
        86_400_000 + 840
    );
    // Gelecek: sayfanın tamamı geri çevrilir, telefon ilerlemez.
    let a = post(
        &hub,
        &p,
        "plays",
        0,
        vec![play_event(5, t, t), play_event(6, t + 5_000, t)],
    );
    assert!(a.skewed);
    let a = post(&hub, &p, "listens", 0, vec![listen_event(5, ms, t + 5_000)]);
    assert!(a.skewed);
    assert_eq!(before(&hub), (1, 1));
    // Çok ileri bir temizleme çizgisi alınmaz ve sorulmaz.
    post(&hub, &p, "plays", t + 5_000, Vec::new());
    post(&hub, &p, "listens", i64::MAX, Vec::new());
    let st = hub.sync_status(&p.dev).events;
    assert!(!st.clear_history && !st.clear_stats);
    // Sınırdan çok olay: fazlası düşer; bilinmeyen ve yinelenen akış yok sayılır.
    let many = (0..MAX_SYNC_EVENTS + 50)
        .map(|n| json!({"key": format!("yt:song{n:07}"), "at": t - 900, "added": t, "value": {"title": ""}}))
        .collect();
    post(&hub, &p, "plays", 0, many);
    assert_eq!(plays(&hub).len(), MAX_SYNC_EVENTS + 1);
    let mut body = p.s.sync_client_request(HOST, &ENV).unwrap().unwrap().body;
    let one = |name: &str| StreamAsk {
        name: name.into(),
        ..Default::default()
    };
    body.streams = vec![one("x"), one("plays"), one("plays"), one("listens")];
    let out = ask_body(&hub, &p, &body);
    assert_eq!(out.streams.len(), 1);
}

fn ask_body(hub: &Store, p: &Phone, body: &SyncRequest) -> SyncResponse {
    let out = hub.sync_hub(&p.dev, HOST, &wire(body), &ENV).unwrap();
    out.unwrap().response
}

#[test]
fn a_hostile_answer_is_refused_whole() {
    let hub = computer();
    let p = sharing(&hub, 1);
    heard(&hub, 1, now());
    let req = p.s.sync_client_request(HOST, &ENV).unwrap().unwrap();
    let good = ask(&p, &hub, &req).unwrap().response;
    let twist: [fn(&mut StreamAnswer); 3] = [
        |a| a.next = -1,
        |a| (a.more, a.next) = (true, 0),
        |a| a.events = vec![json!(null); MAX_SYNC_EVENTS + 1],
    ];
    for t in twist {
        let mut bad = good.clone();
        p.s.conn()
            .execute("UPDATE sync_stream SET pulled = 0", [])
            .unwrap();
        let mut req = p.s.sync_client_request(HOST, &ENV).unwrap().unwrap();
        for s in &mut req.body.streams {
            s.since = 0;
        }
        t(&mut bad.streams[0]);
        assert!(p.s.sync_client_response(HOST, &req, &bad, &ENV).is_err());
        assert!(plays(&p.s).is_empty());
    }
    round(&p, &hub);
    same(&hub, &[&p], "sonra");
}

#[test]
fn a_removed_play_goes_everywhere_and_many_are_asked_first() {
    let hub = computer();
    let (a, b) = (sharing(&hub, 1), sharing(&hub, 2));
    let t = now() - 1000;
    for n in 0..80 {
        hub.record_play(&song(n), t + n as i64).unwrap();
    }
    for p in [&a, &b] {
        round(p, &hub);
    }
    remove(&a.s, 3);
    // Eşe giden bildirimde şarkının adı da kimliği de yok.
    let req = a.s.sync_client_request(HOST, &ENV).unwrap().unwrap();
    let sent = &req.body.streams[0].events;
    assert_eq!(sent.len(), 1);
    assert!(sent[0].get("key").is_none() && sent[0].get("value").is_none());
    for _ in 0..2 {
        round(&a, &hub);
        round(&b, &hub);
    }
    assert_eq!(plays(&hub).len(), 79);
    same(&hub, &[&a, &b], "bir silme");
    quiet(&hub, &[&a, &b]);
    // Uzakta kalmış bir cihaz silineni geri getiremez.
    post(&hub, &a, "plays", 0, vec![play_event(3, t + 3, t + 3)]);
    assert_eq!(plays(&hub).len(), 79);

    // 1 + 60 silme, iki partide: ellinin üstü sorulur.
    for n in 10..40 {
        remove(&a.s, n);
    }
    round(&a, &hub);
    assert_eq!(plays(&hub).len(), 49);
    for n in 40..70 {
        remove(&a.s, n);
    }
    let c = round(&a, &hub);
    assert_eq!((plays(&hub).len(), c.held), (49, 30));
    let st = hub.sync_status(&a.dev).events;
    assert_eq!(st.erase, 30);
    // Yanıt gelmeden öbür telefona geçmez.
    round(&b, &hub);
    assert_eq!(plays(&b.s).len(), 49);
    // Eski bir soruya verilen yanıt yenisini kapatmaz.
    assert_eq!(
        hub.sync_answer_erase(&a.dev, st.erase_id - 1, true)
            .unwrap(),
        0
    );
    assert_eq!(
        hub.sync_answer_erase(&a.dev, st.erase_id, true).unwrap(),
        30
    );
    // Öbür telefonun da kendi freni var.
    round(&b, &hub);
    let st = b.s.sync_status(HOST).events;
    assert_eq!((plays(&b.s).len(), st.erase), (49, 30));
    b.s.sync_answer_erase(HOST, st.erase_id, true).unwrap();
    round(&b, &hub);
    round(&a, &hub);
    assert_eq!(plays(&hub).len(), 19);
    same(&hub, &[&a, &b], "onaylandı");
    // Baştan başlamak freni sıfırlamaz.
    hub.conn()
        .execute("UPDATE sync_stream SET pushed = 0, pulled = 0", [])
        .unwrap();
    hub.conn()
        .execute("UPDATE sync_stream SET erased = erased + 19", [])
        .unwrap();
    remove(&a.s, 5);
    round(&a, &hub);
    let st = hub.sync_status(&a.dev).events;
    assert_eq!((plays(&hub).len(), st.erase), (19, 1));
    hub.sync_answer_erase(&a.dev, st.erase_id, false).unwrap();
    assert_eq!(plays(&hub).len(), 19);
}

#[test]
fn one_of_two_identical_plays_is_not_a_removal() {
    let hub = computer();
    let p = sharing(&hub, 1);
    let t = now();
    p.s.record_play(&song(1), t).unwrap();
    p.s.record_play(&song(1), t).unwrap();
    round(&p, &hub);
    assert_eq!(plays(&hub).len(), 1);
    p.s.remove_play(number(&p.s, "SELECT MAX(seq) FROM plays"))
        .unwrap();
    round(&p, &hub);
    assert_eq!(plays(&hub).len(), 1);
}

#[test]
fn clearing_asks_on_the_other_side_and_later_events_survive() {
    for apply in [true, false] {
        let hub = computer();
        let (a, b) = (sharing(&hub, 1), sharing(&hub, 2));
        let t = now() - 500;
        for n in 0..5 {
            heard(&hub, n, t + n as i64);
        }
        for p in [&a, &b] {
            round(p, &hub);
        }
        a.s.clear_history().unwrap();
        a.s.clear_listen_events().unwrap();
        // Temizledikten sonra yapılan eski tarihli bir içe aktarma temizlemeyle gitmez.
        let old = listen_of(&song(40), (t - 400 * DAY) * 1000);
        a.s.import_listen_events([old], 0, |_| {}, &AtomicBool::new(false))
            .unwrap();
        // B bu arada uzakta dinledi: temizlemeden önce kaydedildi.
        b.s.conn()
            .execute("UPDATE sync_event SET added = added - 100", [])
            .unwrap();
        let c = round(&a, &hub);
        assert_eq!(c.held, 2);
        let st = hub.sync_status(&a.dev).events;
        assert!(st.clear_history && st.clear_stats);
        assert!(!hub.sync_status(&b.dev).events.clear_history);
        // Sorulurken hiçbir şey silinmez, telefona da geri gelmez.
        assert_eq!((plays(&hub).len(), listens(&hub).len()), (5, 6));
        round(&a, &hub);
        assert_eq!((plays(&a.s).len(), listens(&a.s).len()), (0, 1));
        assert_eq!(
            hub.sync_answer_clear(&a.dev, st.clear_id - 2, apply)
                .unwrap(),
            0
        );
        assert_eq!(
            hub.sync_answer_clear(&a.dev, st.clear_id, apply).unwrap(),
            2
        );
        let st = hub.sync_status(&a.dev).events;
        assert!(!st.clear_history && !st.clear_stats);
        round(&a, &hub);
        round(&b, &hub);
        if apply {
            assert_eq!((plays(&hub).len(), listens(&hub).len()), (0, 1));
            assert_eq!(number(&hub, "SELECT COUNT(*) FROM listen_artist_first"), 1);
            // Öbür telefonda da sorulur.
            let st = b.s.sync_status(HOST).events;
            assert!(st.clear_history && st.clear_stats);
            b.s.sync_answer_clear(HOST, st.clear_id, true).unwrap();
            for p in [&a, &b] {
                round(p, &hub);
            }
            same(&hub, &[&a, &b], "temizlendi");
            quiet(&hub, &[&a, &b]);
        } else {
            assert_eq!((plays(&hub).len(), listens(&hub).len()), (5, 6));
            // Aynı temizleme yeniden sorulmaz.
            assert_eq!(round(&a, &hub).held, 0);
            assert_eq!(plays(&a.s).len(), 0);
            assert!(!b.s.sync_status(HOST).events.clear_history);
        }
        // Temizlemeden sonraki dinlemeler her yerde.
        super::regress::later(&hub, &[&a, &b], 5);
        heard(&hub, 30, now());
        round(&a, &hub);
        assert_eq!(plays(&a.s).len(), 1);
    }
}

#[test]
fn an_empty_device_takes_the_mark_without_a_question() {
    let hub = computer();
    let p = sharing(&hub, 1);
    p.s.clear_history().unwrap();
    assert!(p.s.sync_events_dirty(HOST));
    assert_eq!(round(&p, &hub).held, 0);
    assert!(number(&hub, "SELECT mark FROM sync_clear") > 0);
    quiet(&hub, &[&p]);
    // Eşleşmesi olmayan bir cihazda temizleme iz bırakmaz.
    let alone = computer();
    alone.record_play(&song(1), now()).unwrap();
    alone.clear_history().unwrap();
    assert_eq!(number(&alone, "SELECT COUNT(*) FROM sync_clear"), 0);
}

#[test]
fn questions_end_with_the_permission() {
    let hub = computer();
    let p = sharing(&hub, 1);
    heard(&hub, 1, now() - 5);
    round(&p, &hub);
    p.s.clear_history().unwrap();
    round(&p, &hub);
    let st = hub.sync_status(&p.dev).events;
    assert!(st.clear_history);
    hub.lan_set_device_sync(&p.dev, false).unwrap();
    assert!(!hub.sync_status(&p.dev).events.clear_history);
    assert_eq!(hub.sync_answer_clear(&p.dev, st.clear_id, true).unwrap(), 0);
    assert_eq!(plays(&hub).len(), 1);
}

#[test]
fn statistics_that_are_off_neither_go_nor_come() {
    let hub = computer();
    let p = sharing(&hub, 1);
    let t = now();
    heard(&hub, 1, t - 10);
    p.s.set(STATS_ENABLED_KEY, &false).unwrap();
    round(&p, &hub);
    assert_eq!((plays(&p.s).len(), listens(&p.s).len()), (1, 0));
    assert!(!p.s.sync_events_dirty(HOST));
    p.s.set(STATS_ENABLED_KEY, &true).unwrap();
    assert!(p.s.sync_events_dirty(HOST), "telefon kendiliğinden sorar");
    round(&p, &hub);
    same(&hub, &[&p], "telefonda yeniden açıldı");
    // Bilgisayarda kapalı.
    hub.set(STATS_ENABLED_KEY, &false).unwrap();
    heard(&p.s, 2, t - 5);
    round(&p, &hub);
    assert_eq!((plays(&hub).len(), listens(&hub).len()), (2, 1));
    assert!(!p.s.sync_events_dirty(HOST));
    assert!(!p.s.sync_events_behind(HOST, hub_seq(&hub, &p)));
    // Yeni bir dinleme olmadan da telefon haberini alır.
    hub.set(STATS_ENABLED_KEY, &true).unwrap();
    let seq = hub_seq(&hub, &p);
    assert!(p.s.sync_events_behind(HOST, seq));
    hub.set(STATS_ENABLED_KEY, &true).unwrap();
    assert_eq!(hub_seq(&hub, &p), seq, "zaten açıktı");
    round(&p, &hub);
    same(&hub, &[&p], "bilgisayarda yeniden açıldı");
    quiet(&hub, &[&p]);
}

/// Birlikte dinleme iki kendi cihazında: başlangıç her cihazda kendi duyulma anıdır, bu yüzden iki
/// ayrı dinlemedir ve süre iki kez sayılır (bilinen sınır).
#[test]
fn listening_together_on_two_own_devices_counts_twice() {
    let hub = computer();
    let p = sharing(&hub, 1);
    let ms = (now() - 100) * 1000;
    hub.record_listen(listen_of(&song(1), ms)).unwrap();
    p.s.record_listen(listen_of(&song(1), ms + 180)).unwrap();
    round(&p, &hub);
    assert_eq!(listens(&hub).len(), 2);
    same(&hub, &[&p], "birlikte");
}

#[test]
fn the_same_export_on_both_sides_counts_once() {
    let hub = computer();
    let p = pair(&hub, 1);
    let ms = (now() - 90 * DAY) * 1000;
    let export = || {
        (0..300i64).map(move |n| {
            let t = Track {
                provider: "spotify-export".into(),
                id: format!("4uLU6hMCjMI75M1A2tKU{n:02}"),
                ..song(1)
            };
            listen_of(&t, ms + n * 200_000)
        })
    };
    for s in [&hub, &p.s] {
        s.import_listen_events(export(), 180, |_| {}, &AtomicBool::new(false))
            .unwrap();
    }
    allow(&p, &hub);
    round(&p, &hub);
    assert_eq!(listens(&hub).len(), 300);
    same(&hub, &[&p], "dışa aktarma");
    quiet(&hub, &[&p]);
}

#[test]
fn an_event_from_the_future_waits_for_its_time() {
    let hub = computer();
    let p = sharing(&hub, 1);
    let t = now();
    p.s.record_play(&song(1), t + 5_000).unwrap();
    p.s.record_play(&song(2), t).unwrap();
    round(&p, &hub);
    assert_eq!(plays(&hub).len(), 1);
    assert!(!p.s.sync_events_dirty(HOST));
    super::regress::later(&hub, &[&p], 4_600);
    assert!(p.s.sync_events_dirty(HOST));
    round(&p, &hub);
    assert_eq!(plays(&hub).len(), 2);
    quiet(&hub, &[&p]);
}

#[test]
fn a_clear_with_a_wrong_clock_does_not_block_what_follows() {
    let hub = computer();
    let p = sharing(&hub, 1);
    heard(&hub, 1, now() - 100);
    round(&p, &hub);
    p.s.sync_skew_for_test(100 * DAY * 1000);
    p.s.clear_history().unwrap();
    heard(&p.s, 2, now());
    round(&p, &hub);
    round(&p, &hub);
    let st = hub.sync_status(&p.dev).events;
    assert!(st.clear_history, "düzeltilen çizgi ulaştı");
    hub.sync_answer_clear(&p.dev, st.clear_id, true).unwrap();
    round(&p, &hub);
    assert_eq!(plays(&hub).len(), 1);
    same(&hub, &[&p], "saat düzeldi");
}

/// Saati geri kalmış bir telefon (pili bitmiş, saati sıfırlanmış) kendi kayıtlarını bozmaz ve temizleme
/// yeniden sorulmaz.
#[test]
fn a_clock_that_fell_behind_changes_nothing() {
    let hub = computer();
    let p = sharing(&hub, 1);
    p.s.clear_history().unwrap();
    p.s.clear_listen_events().unwrap();
    heard(&p.s, 1, now());
    round(&p, &hub);
    let added = |s: &Store| {
        number(
            s,
            "SELECT SUM(added) FROM sync_event WHERE stream != 'mark'",
        )
    };
    let before = (added(&p.s), added(&hub));
    p.s.sync_skew_for_test(-100 * DAY * 1000);
    heard(&p.s, 2, now() - 1);
    p.s.conn()
        .execute("DELETE FROM plays WHERE id = ?1", [song(2).id])
        .unwrap();
    p.s.conn()
        .execute(
            "DELETE FROM listen_events WHERE track_id = ?1",
            [song(2).id],
        )
        .unwrap();
    assert_eq!(round(&p, &hub).held, 0);
    let st = p.s.sync_status(HOST).events;
    assert!(!st.clear_history && !st.clear_stats);
    assert_eq!((added(&p.s), added(&hub)), before);
    same(&hub, &[&p], "saat geride");
    quiet(&hub, &[&p]);
}

#[test]
fn an_old_play_from_elsewhere_does_not_restart_a_skipped_download() {
    let hub = computer();
    let p = sharing(&hub, 1);
    p.s.record_play(&song(1), now() - 10).unwrap();
    p.s.conn()
        .execute(
            "INSERT INTO auto_download_skipped (provider, track_id, play_seq, quota)
             SELECT provider, id, seq, 1 FROM plays",
            [],
        )
        .unwrap();
    hub.record_play(&song(1), now() - 50).unwrap();
    round(&p, &hub);
    assert_eq!(plays(&p.s).len(), 2);
    assert_eq!(
        number(
            &p.s,
            "SELECT play_seq = (SELECT MAX(seq) FROM plays) FROM auto_download_skipped"
        ),
        1
    );
}

#[test]
fn full_histories_keep_the_same_newest_plays() {
    let hub = computer();
    let t = now();
    let fill = |s: &Store, from: i64, step: i64| {
        s.conn()
            .execute(
                "INSERT INTO plays (provider, id, json, at)
                 WITH RECURSIVE n(i) AS (SELECT 0 UNION ALL SELECT i + 1 FROM n WHERE i < 9999)
                 SELECT 'ytmusic', printf('song%07d', i), json_set(?1, '$.id',
                        printf('song%07d', i)), ?2 - i * ?3 FROM n",
                rusqlite::params![serde_json::to_string(&song(0)).unwrap(), from, step],
            )
            .unwrap();
    };
    fill(&hub, t - 1, 2);
    let p = pair(&hub, 1);
    fill(&p.s, t, 2);
    allow(&p, &hub);
    round(&p, &hub);
    assert_eq!(plays(&hub).len(), 10_000);
    same(&hub, &[&p], "dolu");
    assert_eq!(number(&hub, "SELECT MIN(at) FROM plays"), t - 9_999);
    quiet(&hub, &[&p]);
}

/// Dinleme, tek silme, temizleme, saat kayması, izin, kayıp yanıt ve yeniden eşleşme bir arada.
#[test]
fn random_listening_clearing_and_clocks_converge() {
    let mut met = [0usize; 4];
    for seed in 0..60u64 {
        let mut rng = Rng(0xE7_0000 + seed);
        let hub = computer();
        let count = 1 + rng.below(3);
        let what = format!("tohum {seed}, {count} telefon");
        let mut phones: Vec<Phone> = (1..=count).map(|n| pair(&hub, n as u8)).collect();
        let t = now();
        for p in &phones {
            allow(p, &hub);
        }
        let mut next_dev = 20u8;
        let steps = [-90_000i64, -5_000, -900, 0, 900, 5_000, 90_000];
        for _ in 0..80 {
            let at = rng.below(phones.len());
            let on_hub = rng.below(2) == 0;
            let s = if on_hub { &hub } else { &phones[at].s };
            match rng.below(16) {
                0..=4 => heard_maybe(s, rng.below(9), t - rng.below(400) as i64),
                5 => {
                    let row: Option<i64> = s
                        .conn()
                        .query_row("SELECT seq FROM plays ORDER BY id LIMIT 1", [], |r| {
                            r.get(0)
                        })
                        .optional()
                        .unwrap();
                    if let Some(seq) = row {
                        s.remove_play(seq).unwrap();
                        met[0] += 1;
                    }
                }
                6 if rng.below(3) == 0 => {
                    // Bütün adımlar aynı saniyede koşar; iki temizleme gerçekte öyle değildir.
                    pass(&[&hub], 2);
                    pass(&phones.iter().map(|p| &p.s).collect::<Vec<_>>(), 2);
                    if rng.below(2) == 0 {
                        s.clear_history().unwrap();
                    } else {
                        s.clear_listen_events().unwrap();
                    }
                    met[1] += 1;
                }
                7 => phones[at]
                    .s
                    .sync_skew_for_test(steps[rng.below(steps.len())] * 1000),
                8 => {
                    let p = &phones[at];
                    let req = p.s.sync_client_request(HOST, &ENV).unwrap().unwrap();
                    ask(p, &hub, &req).unwrap();
                }
                9 => {
                    met[2] += answer(&hub, &phones[at].dev) + answer(&phones[at].s, HOST);
                }
                10 if rng.below(3) == 0 => {
                    let p = phones.remove(at);
                    hub.lan_revoke_device(&p.dev).unwrap();
                    next_dev += 1;
                    let p = pair_store(&hub, p.s, next_dev);
                    allow(&p, &hub);
                    phones.push(p);
                    met[3] += 1;
                }
                11 => {
                    hub.lan_set_device_sync(&phones[at].dev, false).unwrap();
                    round(&phones[at], &hub);
                    hub.lan_set_device_sync(&phones[at].dev, true).unwrap();
                }
                _ => drop(round(&phones[at], &hub)),
            }
        }
        for _ in 0..4 {
            for p in &phones {
                round(p, &hub);
                answer(&hub, &p.dev);
                answer(&p.s, HOST);
            }
        }
        let all: Vec<&Phone> = phones.iter().collect();
        for p in &all {
            round(p, &hub);
        }
        if all
            .iter()
            .any(|p| listens(&p.s) != listens(&hub) || plays(&p.s) != plays(&hub))
        {
            for s in all.iter().map(|p| &p.s).chain([&hub]) {
                let marks = rows(s, "SELECT stream, mark || '/' || asked, 0 FROM sync_clear");
                let added = "SELECT stream, coalesce(from_peer, ''), added FROM sync_event";
                eprintln!("{what}: {marks:?} {:?}", rows(s, added));
            }
        }
        same(&hub, &all, &what);
        quiet(&hub, &all);
    }
    println!("silme, temizleme, yanıt, yeniden eşleşme: {met:?}");
    assert!(met.iter().all(|n| *n >= 20), "{met:?}");
}

/// Bu kadar saniye geçer; saatlerin farkı aynı kalır.
fn pass(stores: &[&Store], secs: i64) {
    for s in stores {
        s.conn()
            .execute(
                "UPDATE sync_self SET clock_offset_ms = clock_offset_ms + ?1",
                [secs * 1000],
            )
            .unwrap();
    }
}

/// Bilgisayarda izin kapanınca temizleme sorusu düşer; açılınca yeni bir olay olmadan da yeniden sorulur.
#[test]
fn a_dropped_clear_question_is_asked_again() {
    let hub = computer();
    let p = sharing(&hub, 1);
    heard(&hub, 1, now() - 9);
    round(&p, &hub);
    p.s.clear_listen_events().unwrap();
    round(&p, &hub);
    let asked = |p: &Phone| hub.sync_status(&p.dev).events.clear_stats;
    assert!(asked(&p));
    hub.lan_set_device_sync(&p.dev, false).unwrap();
    round(&p, &hub);
    assert!(!asked(&p));
    hub.lan_set_device_sync(&p.dev, true).unwrap();
    round(&p, &hub);
    assert!(asked(&p));
    assert_eq!(answer(&hub, &p.dev), 1);
    round(&p, &hub);
    same(&hub, &[&p], "yeniden soruldu");
    quiet(&hub, &[&p]);
}

/// Temizlemeyle aynı saniyede bilgisayarda dinlenen, soru yeniden sorulsa da telefonda kalır.
#[test]
fn a_play_right_after_a_clear_survives_a_new_pairing() {
    let hub = computer();
    let p = sharing(&hub, 1);
    let t = now();
    hub.record_play(&song(1), t - 9).unwrap();
    round(&p, &hub);
    hub.clear_history().unwrap();
    hub.record_play(&song(2), t).unwrap();
    round(&p, &hub);
    assert!(p.s.sync_status(HOST).events.clear_history);
    // Yeni eşleşme soruyu düşürür; çizgi yeniden gelince baştan sorulur.
    hub.lan_revoke_device(&p.dev).unwrap();
    let p = pair_store(&hub, p.s, 9);
    allow(&p, &hub);
    round(&p, &hub);
    round(&p, &hub);
    assert_eq!(answer(&p.s, HOST), 1);
    same(&hub, &[&p], "yeniden eşleşti");
    assert_eq!(plays(&hub).len(), 1);
}

/// Saatler düzeltilmeyecek kadar az farklıyken de temizleme öncekileri kapsar, sonrakini kapsamaz.
#[test]
fn a_clear_from_a_slightly_fast_clock_covers_what_was_before_it() {
    let hub = computer();
    let (a, b) = (sharing(&hub, 1), sharing(&hub, 2));
    let t = now();
    hub.record_play(&song(1), t - 9).unwrap();
    a.s.sync_skew_for_test(1_500);
    a.s.record_play(&song(2), t - 8).unwrap();
    round(&a, &hub);
    assert_eq!(plays(&hub).len(), 2);
    a.s.clear_history().unwrap();
    round(&a, &hub);
    pass(&[&hub, &a.s, &b.s], 2);
    b.s.record_play(&song(3), t).unwrap();
    round(&b, &hub);
    let st = hub.sync_status(&a.dev).events;
    assert!(st.clear_history);
    hub.sync_answer_clear(&a.dev, st.clear_id, true).unwrap();
    let left: Vec<_> = plays(&hub).into_iter().map(|p| p.1).collect();
    assert_eq!(left, [song(3).id]);
    for _ in 0..2 {
        round(&a, &hub);
        round(&b, &hub);
        answer(&b.s, HOST);
    }
    same(&hub, &[&a, &b], "az farklı saat");
}

fn heard_maybe(s: &Store, n: usize, at: i64) {
    s.record_play(&song(n), at).unwrap();
    s.record_listen(listen_of(&song(n), at * 1000)).unwrap();
}

fn answer(s: &Store, peer: &str) -> usize {
    let st = s.sync_status(peer).events;
    s.sync_answer_clear(peer, st.clear_id, true).unwrap()
        + s.sync_answer_erase(peer, st.erase_id, true).unwrap()
}

#[test]
fn every_request_uses_an_index() {
    let hub = computer();
    let p = sharing(&hub, 1);
    let _ = p;
    let conn = hub.conn();
    for (sql, n) in [
        (
            "SELECT seq FROM sync_event WHERE stream = ?1 AND seq > ?2 ORDER BY seq",
            2,
        ),
        (
            "SELECT seq FROM sync_event WHERE late = 1 AND at <= ?1 ORDER BY at",
            1,
        ),
        ("SELECT e.seq FROM sync_event e WHERE e.added > ?1", 1),
        ("SELECT 1 FROM sync_event WHERE uid = ?1", 1),
        (
            "DELETE FROM sync_event WHERE stream = ?1 AND local_id = ?2",
            2,
        ),
        (
            "SELECT seq FROM plays WHERE at = ?1 AND provider = ?2 AND id = ?3",
            3,
        ),
    ] {
        let plan: Vec<String> = conn
            .prepare(&format!("EXPLAIN QUERY PLAN {sql}"))
            .unwrap()
            .query_map(rusqlite::params_from_iter(vec![1i64; n]), |r| r.get(3))
            .unwrap()
            .collect::<Result<_, _>>()
            .unwrap();
        let plan = plan.join("; ");
        assert!(
            plan.contains("SEARCH") && !plan.contains("SCAN") && !plan.contains("TEMP B-TREE"),
            "{sql}: {plan}"
        );
    }
}

/// 100.000 dinleme ilk kez taşınır. Süreler yazdırılır; en uzun işlem, arayüzün depo kilidini en çok
/// ne kadar bekleyebileceğidir.
#[test]
#[ignore = "ölçüm, elle"]
fn a_hundred_thousand_events() {
    let dir = tempfile::tempdir().unwrap();
    let hub = Store::open(&dir.path().join("hub.db")).unwrap();
    hub.lan_host_state(HOST).unwrap();
    let start = now() * 1000 - 100_000 * 200_000;
    let events = (0..100_000i64).map(|n| {
        let mut e = listen_of(&song((n % 3_000) as usize), start + n * 200_000);
        e.artists[0].name = format!("Sanatçı {}", n % 700);
        e.artists[0].id = Some(format!("UC{:022}", n % 700));
        e
    });
    hub.import_listen_events(events, 180, |_| {}, &AtomicBool::new(false))
        .unwrap();
    let p = pair_store(&hub, Store::open(&dir.path().join("phone.db")).unwrap(), 1);
    let at = std::time::Instant::now();
    hub.sync_prepare().unwrap();
    println!("kurulum (yedek, geri doldurma): {:?}", at.elapsed());
    round(&p, &hub);
    allow(&p, &hub);
    let begin = std::time::Instant::now();
    let (mut steps, mut bytes) = (0, 0);
    let mut longest = [std::time::Duration::ZERO; 3];
    loop {
        steps += 1;
        let mut timed =
            |i: usize, at: std::time::Instant| longest[i] = longest[i].max(at.elapsed());
        let at = std::time::Instant::now();
        let req = p.s.sync_client_request(HOST, &ENV).unwrap().unwrap();
        timed(0, at);
        let at = std::time::Instant::now();
        let out = ask(&p, &hub, &req).unwrap();
        timed(1, at);
        bytes += serde_json::to_vec(&out.response).unwrap().len();
        let at = std::time::Instant::now();
        let step =
            p.s.sync_client_response(HOST, &req, &out.response, &ENV)
                .unwrap();
        timed(2, at);
        if !step.again {
            break;
        }
    }
    println!(
        "100.000 olay: {:?}, {steps} istek, {} KiB, en uzun (istek, bilgisayar, yanıt): {longest:?}",
        begin.elapsed(),
        bytes / 1024
    );
    assert_eq!(listens(&p.s).len(), 100_000);
    quiet(&hub, &[&p]);
}
