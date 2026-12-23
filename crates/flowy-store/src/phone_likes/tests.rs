//! Single cases, and a randomized model test: whatever the network, the computers and the pairing
//! do, the heart on the phone is what the user chose last.

use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::sync::Arc;
use std::sync::atomic::{AtomicI64, Ordering};

use super::*;
use crate::lan_migration::{MigEnv, MigSelection};
use crate::library_ops::{OpResult, OpStatus, RawOp};
use crate::{LanEntry, LanHostRecord};

const HOSTS: [&str; 2] = [
    "11111111-1111-4111-8111-111111111111",
    "22222222-2222-4222-8222-222222222222",
];
const SONGS: usize = 4;
const DEVICE: &str = "00000000-0000-4000-8000-000000000007";

fn vid(n: usize) -> String {
    format!("vid{n:08}")
}

fn track(n: usize) -> Track {
    Track {
        provider: "ytmusic".into(),
        id: vid(n),
        title: format!("Şarkı {n}"),
        artists: vec![],
        album: None,
        duration_ms: None,
        thumbnails: vec![],
        explicit: false,
        view_count: None,
    }
}

fn op_song(n: usize) -> OpTrack {
    OpTrack::Ytmusic {
        id: vid(n),
        title: format!("Şarkı {n}"),
        artists: vec![],
        album: None,
        duration_ms: None,
    }
}

fn hosts(n: usize) -> Vec<PhoneHost> {
    HOSTS
        .iter()
        .map(|h| PhoneHost {
            host_id: (*h).into(),
            takes_ops: true,
            song: Some(op_song(n)),
        })
        .collect()
}

fn env() -> MigEnv {
    MigEnv {
        valid_video_id: |id| id.starts_with("vid"),
    }
}

/// A computer: its likes, and its log of the ops it applied.
#[derive(Default)]
struct Pc {
    likes: BTreeSet<usize>,
    log: HashMap<String, i64>,
    seq: i64,
    revision: i64,
}

impl Pc {
    /// Applies an op it does not know yet; one it knows is answered from the log.
    fn apply(&mut self, raw: &RawOp) -> OpResult {
        let known = self.log.get(&raw.op_id).copied();
        if known.is_none() {
            let before = self.likes.clone();
            match serde_json::from_value::<LibraryOp>(raw.op.clone()).unwrap() {
                LibraryOp::LikeSet { track } => {
                    self.likes.insert(number(&track.key()));
                }
                LibraryOp::LikeUnset { track } => {
                    self.likes.remove(&number(&track));
                }
                LibraryOp::LikesImport { items } => {
                    self.likes.extend(items.iter().map(|t| number(&t.key())));
                }
                other => panic!("beklenmeyen işlem {other:?}"),
            }
            self.seq += 1;
            self.log.insert(raw.op_id.clone(), self.seq);
            if self.likes == before {
                return answer(&raw.op_id, OpStatus::AlreadyApplied, Some(self.seq), None);
            }
            self.revision += 1;
            return answer(&raw.op_id, OpStatus::Applied, Some(self.seq), None);
        }
        answer(&raw.op_id, OpStatus::AlreadyApplied, known, None)
    }
}

fn number(key: &crate::OpTrackKey) -> usize {
    song_key(key).1[3..].parse().unwrap()
}

fn answer(id: &str, status: OpStatus, host_seq: Option<i64>, code: Option<&str>) -> OpResult {
    OpResult {
        op_id: id.into(),
        status,
        host_seq,
        added: None,
        skipped: None,
        reason: None,
        code: code.map(Into::into),
        mapped_playlist_id: None,
    }
}

/// splitmix64: the same runs on every machine.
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

/// A request that left and has no answer yet.
struct Flight {
    host: usize,
    ops: Vec<RawOp>,
}

struct World {
    s: Store,
    now: Arc<AtomicI64>,
    pcs: [Pc; 2],
    flight: Option<Flight>,
    /// Paired, its list never read yet.
    unread: [bool; 2],
    /// The last list read of each computer.
    list: [BTreeSet<usize>; 2],
    /// The user's last word per song; `None` while a computer paired anew has a say of its own.
    wish: BTreeMap<usize, Option<bool>>,
    trace: Vec<String>,
}

impl World {
    fn new(rng: &mut Rng) -> World {
        let now = Arc::new(AtomicI64::new(1_700_000_000));
        let c = now.clone();
        let s = Store::open_in_memory()
            .unwrap()
            .with_clock(Arc::new(move || c.load(Ordering::SeqCst)));
        let mut w = World {
            s,
            now,
            pcs: Default::default(),
            flight: None,
            unread: [false; 2],
            list: Default::default(),
            wish: BTreeMap::new(),
            trace: Vec::new(),
        };
        for h in 0..2 {
            for n in 0..SONGS {
                if rng.below(5) == 0 {
                    w.pcs[h].likes.insert(n);
                }
            }
            w.pair(h);
            w.refresh(h);
        }
        for n in 0..SONGS {
            if rng.below(6) == 0 {
                w.s.like(&track(n)).unwrap();
            }
            let on = w.heart(n);
            w.wish.insert(n, Some(on));
        }
        w
    }

    fn pair(&self, h: usize) {
        self.s
            .lan_host_put(&LanHostRecord {
                host_id: HOSTS[h].into(),
                label: "PC".into(),
                address: "127.0.0.1".into(),
                port: 1,
                fingerprint: "f".into(),
                device_id: DEVICE.into(),
                paired_at: 1,
                active_snapshot: None,
                catalog_revision: 0,
                refreshed_at: None,
                stale: false,
            })
            .unwrap();
    }

    fn heart(&self, n: usize) -> bool {
        self.s.phone_heart(&track(n), &hosts(n)).unwrap()
    }

    fn home(&self) -> Option<usize> {
        let id = self.s.lan_account_home().unwrap()?;
        HOSTS.iter().position(|h| *h == id)
    }

    fn tap(&mut self, n: usize, want: bool) {
        let shown = self.heart(n);
        match self.s.phone_set_like(&track(n), want, &hosts(n)).unwrap() {
            LikeOutcome::OtherComputer => {
                assert!(shown && !want, "yalnız kaldırma başka bilgisayara kalır");
            }
            LikeOutcome::Refused(e) => panic!("{e}"),
            LikeOutcome::Unchanged => assert_eq!(shown, want),
            _ => {
                self.wish.insert(n, Some(want));
            }
        }
    }

    /// The computer's list arrives, as the account's or as what it shares.
    fn refresh(&mut self, h: usize) {
        let (s, pc) = (&self.s, &self.pcs[h]);
        let snap = s.lan_mirror_begin(HOSTS[h]).unwrap();
        for (i, n) in pc.likes.iter().enumerate() {
            let json = serde_json::to_string(&LanEntry::Ref {
                provider: "ytmusic".into(),
                id: vid(*n),
                title: "t".into(),
                artists: vec![],
                album: None,
                duration_ms: None,
            })
            .unwrap();
            s.lan_mirror_put_like(HOSTS[h], snap, i as i64, &json)
                .unwrap();
        }
        let sync = s.lan_host_sync(HOSTS[h]).unwrap().unwrap();
        if sync.account_home && sync.mirror_scope == "account" {
            s.lan_account_activate(HOSTS[h], snap, pc.revision, DEVICE, pc.seq, "g")
                .unwrap();
        } else {
            s.lan_mirror_activate(HOSTS[h], snap, pc.revision, DEVICE)
                .unwrap();
        }
        self.list[h] = self.pcs[h].likes.clone();
        if std::mem::take(&mut self.unread[h]) {
            // The first list of a computer paired anew is news, not something that came back.
            for n in self.pcs[h].likes.clone() {
                self.wish.insert(n, None);
            }
        }
    }

    fn hello(&mut self, h: usize, edits: bool) {
        if self.home() != Some(h) {
            return;
        }
        if edits {
            self.s.lan_set_mirror_scope(HOSTS[h], "account").unwrap();
            self.s.lan_outbox_resume(HOSTS[h]).unwrap();
        } else {
            self.s.lan_outbox_pause(HOSTS[h], "edits_off").unwrap();
        }
    }

    fn send(&mut self, max: usize) -> bool {
        let Some(host) = self.home().filter(|_| self.flight.is_none()) else {
            return false;
        };
        let batch = self
            .s
            .lan_outbox_take_batch(HOSTS[host], max, 1 << 20)
            .unwrap();
        if batch.is_empty() {
            return false;
        }
        self.flight = Some(Flight {
            host,
            ops: batch.into_iter().map(|o| o.raw).collect(),
        });
        true
    }

    /// The request reaches the computer or not, and its answer arrives in one of the ways it can.
    fn arrive(&mut self, kind: usize, rng: &mut Rng) {
        let Some(f) = self.flight.take() else { return };
        let (s, pc, host) = (&self.s, &mut self.pcs[f.host], HOSTS[f.host]);
        let ids: Vec<String> = f.ops.iter().map(|o| o.op_id.clone()).collect();
        let later = |permanent: bool, unknown: bool| {
            s.lan_outbox_retry_later(host, &ids, permanent, unknown)
                .unwrap();
        };
        match kind {
            // No connection.
            0 => later(false, false),
            // Turned away at the door.
            1 => {
                s.lan_outbox_pause_refused(host, "edits_off", &ids).unwrap();
            }
            // Not understood (404 ...).
            2 => later(true, false),
            // Applied (all or a first part), the answer lost, unreadable, or the app killed.
            3..=5 => {
                for raw in f.ops.iter().take(rng.below(ids.len() + 1)) {
                    pc.apply(raw);
                }
                match kind {
                    3 => later(false, true),
                    4 => later(true, true),
                    _ => {
                        s.lan_outbox_recover().unwrap();
                    }
                }
            }
            // Every op its own code, or (from 8 on) all taken; the results in any order.
            _ => {
                let mut results: Vec<OpResult> = f
                    .ops
                    .iter()
                    .map(|raw| {
                        let id = &raw.op_id;
                        if pc.log.contains_key(id) || kind >= 8 {
                            return pc.apply(raw);
                        }
                        let not = |code| answer(id, OpStatus::NotProcessed, None, Some(code));
                        match rng.below(9) {
                            0 => answer(id, OpStatus::Rejected, None, Some("quota")),
                            1 => answer(id, OpStatus::Rejected, None, Some("bad_op")),
                            2 => {
                                pc.seq += 1;
                                answer(id, OpStatus::Dropped, Some(pc.seq), None)
                            }
                            3 => not("busy"),
                            4 => not("edits_off"),
                            5 => not("backup_quota_full"),
                            _ => pc.apply(raw),
                        }
                    })
                    .collect();
                for i in (1..results.len()).rev() {
                    results.swap(i, rng.below(i + 1));
                }
                let done =
                    s.lan_outbox_apply_response(host, &ids, &results, pc.seq, "g", pc.revision);
                assert!(done.is_ok(), "{done:?}");
            }
        }
    }

    /// A request on its way lands (or a part of it, or nothing) before the pairing goes; one of
    /// an ended pairing is not taken later.
    fn forget_and_pair_again(&mut self, h: usize, rng: &mut Rng) {
        if let Some(f) = self.flight.take_if(|f| f.host == h) {
            for raw in f.ops.iter().take(rng.below(f.ops.len() + 1)) {
                self.pcs[h].apply(raw);
            }
        }
        self.s.lan_host_remove(HOSTS[h]).unwrap();
        // A like the phone only shows from the computer's list goes with that list; every other
        // one stays.
        for n in std::mem::take(&mut self.list[h]) {
            if self.wish[&n] == Some(true) {
                self.wish.insert(n, None);
            }
        }
        self.check("unutuldu");
        self.pair(h);
        self.unread[h] = true;
    }

    fn step(&mut self, rng: &mut Rng) {
        let what = rng.below(100);
        let (n, h) = (rng.below(SONGS), rng.below(2));
        let label = match what {
            0..=19 => {
                self.tap(n, true);
                format!("beğen {n}")
            }
            20..=39 => {
                self.tap(n, false);
                format!("kaldır {n}")
            }
            // A request leaves, or the one on its way is answered.
            40..=75 => {
                if self.flight.is_some() {
                    let kind = rng.below(10);
                    self.arrive(kind, rng);
                    format!("yanıt {kind}")
                } else {
                    self.pass(if rng.below(3) == 0 { 0 } else { 120 });
                    let max = 1 + rng.below(6);
                    format!("gönder {max}: {}", self.send(max))
                }
            }
            76..=81 => {
                self.refresh(h);
                format!("liste {h}")
            }
            82..=84 => {
                self.hello(h, true);
                format!("izin açık {h}")
            }
            85 => {
                self.hello(h, false);
                format!("izin kapalı {h}")
            }
            86..=87 => {
                let k = self
                    .home()
                    .map(|h| self.s.lan_outbox_discard_unsent(HOSTS[h]).unwrap());
                format!("bekleyenleri sil: {k:?}")
            }
            88 => {
                self.s.lan_set_account_home(HOSTS[h]).unwrap();
                format!("ev {h}")
            }
            89 => {
                let moved = self
                    .s
                    .lan_set_account_home_if_unproven(HOSTS[h], HOSTS[1 - h])
                    .unwrap();
                format!("kanıtsız ev {h}: {moved}")
            }
            90 => {
                self.forget_and_pair_again(h, rng);
                format!("unut {h}")
            }
            91 => {
                self.s.lan_outbox_recover().unwrap();
                self.flight = None;
                "yeniden başlat".into()
            }
            92..=94 => {
                self.pass(120);
                "bekle".into()
            }
            95 => {
                self.upkeep(2 * 86_400);
                "iki gün".into()
            }
            96 => {
                self.upkeep(8 * 86_400);
                "sekiz gün".into()
            }
            _ => {
                let started = self.home().is_some_and(|h| {
                    self.s
                        .lan_migration_start(
                            HOSTS[h],
                            &MigSelection {
                                include_likes: true,
                                playlists: vec![],
                            },
                            &env(),
                        )
                        .is_ok()
                });
                self.s.lan_migration_pump(&env()).unwrap();
                format!("taşı: {started}")
            }
        };
        self.check(&label);
    }

    fn pass(&self, secs: i64) {
        self.now.fetch_add(secs, Ordering::SeqCst);
    }

    /// What the sender and the pages do now and then.
    fn upkeep(&self, secs: i64) {
        self.pass(secs);
        for h in HOSTS {
            self.s.lan_outbox_expire_given_up(h).unwrap();
            let now_ms = self.now.load(Ordering::SeqCst) * 1000;
            self.s
                .lan_outbox_discard_stale_failed(h, now_ms, 86_400_000)
                .unwrap();
            self.s.lan_outbox_resume_quota(h, false).unwrap();
        }
        if let Some(h) = self.home() {
            self.s.lan_outbox_retry_failed(HOSTS[h]).unwrap();
        }
    }

    /// The heart of every song is the user's last word on it.
    fn check(&mut self, label: &str) {
        let hearts: String = (0..SONGS)
            .map(|n| if self.heart(n) { '1' } else { '0' })
            .collect();
        self.trace.push(format!("{label}  [{hearts}]"));
        for (n, wish) in &self.wish {
            let Some(wish) = *wish else { continue };
            let heart = self.heart(*n);
            if heart != wish {
                let rows: Vec<String> = HOSTS
                    .iter()
                    .flat_map(|h| self.s.lan_outbox_list(h).unwrap())
                    .map(|o| {
                        format!(
                            "{} {} {} {:?} {}",
                            o.seq, o.kind, o.state, o.last_error, o.raw.op
                        )
                    })
                    .collect();
                panic!(
                    "şarkı {n}: istenen {wish}, görünen {heart}\n{}\n{}",
                    self.trace.join("\n"),
                    rows.join("\n")
                );
            }
        }
    }

    /// Everything comes right again: permission, connection, answers, lists, time.
    fn settle(&mut self, rng: &mut Rng) {
        self.s.lan_outbox_recover().unwrap();
        self.flight = None;
        for round in 0..3 {
            for h in 0..2 {
                self.hello(h, true);
                self.check("son: izin");
            }
            self.upkeep(2 * 86_400);
            self.check("son: bakım");
            while self.send(50) {
                self.check("son: gönder");
                self.arrive(9, rng);
                self.check("son: yanıt");
            }
            for h in 0..2 {
                self.refresh(h);
                self.check(&format!("son: liste {h} ({round})"));
            }
        }
        if let Some(h) = self.home() {
            assert!(!self.s.lan_outbox_has_active(HOSTS[h]), "kuyruk boşalmadı");
        }
    }
}

fn run(seed: u64, steps: usize) {
    let mut rng = Rng(seed);
    let mut w = World::new(&mut rng);
    w.trace.push(format!("tohum {seed}"));
    for _ in 0..steps {
        w.step(&mut rng);
    }
    w.settle(&mut rng);
}

fn quiet(rng: u64) -> World {
    let mut w = World::new(&mut Rng(rng));
    for h in 0..2 {
        w.pcs[h].likes.clear();
        w.refresh(h);
    }
    for n in 0..SONGS {
        w.s.unlike("ytmusic", &vid(n)).unwrap();
        w.wish.insert(n, Some(false));
    }
    w.check("başlangıç");
    w
}

/// O-5a: the computer is forgotten between the look at the pairings and the tap, or the home
/// moved: the tap still counts.
#[test]
fn a_tap_during_a_pairing_change_is_not_lost() {
    let w = quiet(1);
    let seen = hosts(0);
    w.s.lan_host_remove(HOSTS[0]).unwrap();
    w.s.lan_host_remove(HOSTS[1]).unwrap();
    assert_eq!(
        w.s.phone_set_like(&track(0), true, &seen).unwrap(),
        LikeOutcome::Local
    );
    let w = quiet(1);
    let seen = hosts(0);
    w.s.lan_set_account_home(HOSTS[0]).unwrap();
    w.s.lan_set_account_home(HOSTS[1]).unwrap();
    assert_eq!(
        w.s.phone_set_like(&track(0), true, &seen).unwrap(),
        LikeOutcome::Account
    );
    assert_eq!(w.s.lan_outbox_list(HOSTS[1]).unwrap().len(), 1);
    assert!(w.s.lan_outbox_list(HOSTS[0]).unwrap().is_empty());
}

/// O-5b: a song unliked while the chunk of the library move that carries it waits, or is on its
/// way, is not liked on the computer in the end.
#[test]
fn an_unlike_wins_over_a_waiting_import() {
    for sent in [false, true] {
        let mut rng = Rng(7);
        let mut w = quiet(1);
        for n in 0..2 {
            w.s.like(&track(n)).unwrap();
            w.wish.insert(n, Some(true));
        }
        w.s.lan_set_account_home(HOSTS[0]).unwrap();
        w.s.lan_migration_start(
            HOSTS[0],
            &MigSelection {
                include_likes: true,
                playlists: vec![],
            },
            &env(),
        )
        .unwrap();
        w.s.lan_migration_pump(&env()).unwrap();
        if sent {
            assert!(w.send(9));
        }
        w.tap(0, false);
        w.check("kaldırıldı");
        if sent {
            w.arrive(3, &mut rng);
        }
        w.settle(&mut rng);
        assert_eq!(w.pcs[0].likes, BTreeSet::from([1]), "gönderilmişti: {sent}");
    }
}

/// Random sequences of everything that can happen to a like. After every single step the heart
/// is the user's last word; at the end, with everything working again, it still is.
///
/// The seeds are fixed: 1 to 300, and every other one that ever found a fault. A longer
/// search by hand: `FLOWY_MODEL_SEEDS=1000-20000`.
#[test]
fn the_heart_is_always_the_users_last_word() {
    let asked = std::env::var("FLOWY_MODEL_SEEDS").ok().and_then(|v| {
        let (a, b) = v.split_once('-')?;
        Some((a.parse().ok()?, b.parse().ok()?))
    });
    let (first, last): (u64, u64) = asked.unwrap_or((1, 300));
    for seed in (first..=last).chain([565, 1358, 5517, 5853, 8254, 77259]) {
        run(seed, 60);
    }
}
