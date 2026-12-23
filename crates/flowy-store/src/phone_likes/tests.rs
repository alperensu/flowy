//! Single cases, and a randomized model test: whatever the network, the computers and the pairing
//! do, the heart on the phone is what the user chose last.

use std::collections::{BTreeMap, BTreeSet};
use std::sync::Arc;
use std::sync::atomic::{AtomicI64, Ordering};

use super::*;
use crate::lan_migration::{MigEnv, MigSelection};
use crate::library_ops::{OpEnv, OpResult, OpStatus, OpsError, OpsOutcome, OpsRequest, RawOp};
use crate::{LanEntry, LanHostRecord};

const HOSTS: [&str; 2] = [
    "11111111-1111-4111-8111-111111111111",
    "22222222-2222-4222-8222-222222222222",
];
const SONGS: usize = 4;
const DEVICE: &str = "00000000-0000-4000-8000-000000000007";
const CLIENT: &str = "00000000-0000-4000-8000-000000000008";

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

fn hosts_with(n: usize, takes_ops: [bool; 2]) -> Vec<PhoneHost> {
    HOSTS
        .iter()
        .zip(takes_ops)
        .map(|(h, takes_ops)| PhoneHost {
            host_id: (*h).into(),
            takes_ops,
            song: Some(op_song(n)),
        })
        .collect()
}

fn hosts(n: usize) -> Vec<PhoneHost> {
    hosts_with(n, [true; 2])
}

fn env() -> MigEnv {
    MigEnv {
        valid_video_id: |id| id.starts_with("vid"),
    }
}

/// A computer: a real store that takes the phone's ops with the real code.
struct Pc {
    s: Store,
}

impl Pc {
    fn new(clock: crate::Clock) -> Pc {
        let s = Store::open_in_memory().unwrap().with_clock(clock);
        s.lan_host_state(HOSTS[0]).unwrap();
        s.lan_add_device_with_perms(DEVICE, "Telefon", &[7u8; 32], true, true, None)
            .unwrap();
        Pc { s }
    }

    fn likes(&self) -> BTreeSet<usize> {
        self.s
            .liked()
            .unwrap()
            .iter()
            .map(|t| t.id[3..].parse().unwrap())
            .collect()
    }

    fn take(&self, acked_through: i64, ops: &[RawOp]) -> OpsOutcome {
        self.s
            .apply_library_ops(
                &OpsRequest {
                    device_id: DEVICE,
                    client_id: Some(CLIENT),
                    acked_through,
                    ops,
                },
                &OpEnv {
                    valid_video_id: |id| id.starts_with("vid"),
                    video_thumbnails: |_| Vec::new(),
                },
            )
            .unwrap()
    }

    /// The highest place in its log it gave this phone.
    fn applied(&self) -> i64 {
        self.take(0, &[]).device_applied_seq
    }

    /// What its owner does there.
    fn owner(&self, n: usize, want: bool) {
        if want {
            self.s.like(&track(n)).unwrap();
        } else {
            self.s.unlike("ytmusic", &vid(n)).unwrap();
        }
        self.s.lan_bump_library_seq().unwrap();
    }
}

fn number(key: &crate::OpTrackKey) -> usize {
    song_key(key).1[3..].parse().unwrap()
}

fn songs_or_none(raw: &RawOp) -> Vec<usize> {
    match serde_json::from_value::<LibraryOp>(raw.op.clone()) {
        Ok(
            LibraryOp::LikeSet { .. } | LibraryOp::LikeUnset { .. } | LibraryOp::LikesImport { .. },
        ) => songs(raw),
        _ => Vec::new(),
    }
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
    acked_through: i64,
}

/// The songs an op is about.
fn songs(raw: &RawOp) -> Vec<usize> {
    match serde_json::from_value::<LibraryOp>(raw.op.clone()).unwrap() {
        LibraryOp::LikeSet { track } => vec![number(&track.key())],
        LibraryOp::LikeUnset { track } => vec![number(&track)],
        LibraryOp::LikesImport { items } => items.iter().map(|t| number(&t.key())).collect(),
        other => panic!("beklenmeyen işlem {other:?}"),
    }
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
    /// The computer whose account took a tap on the song, while nothing happened that may keep
    /// that tap from it (refused, given up, discarded, another home ...): in the end it has the
    /// user's last word.
    told: [Option<usize>; SONGS],
    /// The computer the last tap on the song was meant for, whatever became of it.
    asked: [Option<usize>; SONGS],
    /// What the owner of a computer did there with a song the phone holds nothing of: the phone
    /// shows it with the next list.
    owners_word: [[Option<bool>; SONGS]; 2],
    /// The computer took the phone's unlike of the song, and the phone said nothing of it since:
    /// when its owner likes it again (`true`), the phone shows that, whatever happened before.
    taken: [[Option<bool>; SONGS]; 2],
    takes_ops: [bool; 2],
    /// Likes a computer's owner made that the phone has not read yet.
    news: [BTreeSet<usize>; 2],
    /// What the computer does not understand is given up at the first try, and tried again soon.
    hasty: bool,
    trace: Vec<String>,
}

impl World {
    fn new(rng: &mut Rng) -> World {
        let now = Arc::new(AtomicI64::new(1_700_000_000));
        let c = now.clone();
        let s = Store::open_in_memory()
            .unwrap()
            .with_clock(Arc::new(move || c.load(Ordering::SeqCst)));
        let c = now.clone();
        let clock: crate::Clock = Arc::new(move || c.load(Ordering::SeqCst));
        let mut w = World {
            s: s.with_phone(true),
            now,
            pcs: [Pc::new(clock.clone()), Pc::new(clock)],
            told: [None; SONGS],
            asked: [None; SONGS],
            owners_word: Default::default(),
            taken: Default::default(),
            news: Default::default(),
            takes_ops: [rng.below(8) != 0, rng.below(8) != 0],
            flight: None,
            unread: [false; 2],
            list: Default::default(),
            wish: BTreeMap::new(),
            hasty: false,
            trace: Vec::new(),
        };
        for h in 0..2 {
            for n in 0..SONGS {
                if rng.below(5) == 0 {
                    w.pcs[h].owner(n, true);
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

    fn hosts(&self, n: usize) -> Vec<PhoneHost> {
        hosts_with(n, self.takes_ops)
    }

    fn tap(&mut self, n: usize, want: bool) {
        let shown = self.heart(n);
        let done = self
            .s
            .phone_set_like(&track(n), want, &self.hosts(n))
            .unwrap();
        match done {
            LikeOutcome::OtherComputer => {
                assert!(shown && !want, "yalnız kaldırma başka bilgisayara kalır");
            }
            LikeOutcome::Refused(e) => {
                assert_eq!(e, EnqueueError::Full);
                assert_eq!(
                    self.heart(n),
                    shown,
                    "yazılamayan dokunuş bir şey değiştirmez"
                );
            }
            LikeOutcome::Unchanged => assert_eq!(shown, want),
            _ => {
                self.wish.insert(n, Some(want));
                self.told[n] = match done {
                    LikeOutcome::Local => None,
                    _ => self.home(),
                };
                self.asked[n] = self.told[n];
                for words in &mut self.owners_word {
                    words[n] = None;
                }
                for taken in &mut self.taken {
                    taken[n] = None;
                }
            }
        }
    }

    /// The owner of a computer likes or unlikes there. Whose word is last is open now, except
    /// when the phone holds nothing of the song.
    fn owner(&mut self, h: usize, n: usize, want: bool) {
        let phone_knows = self.s.is_liked("ytmusic", &vid(n)).unwrap()
            || HOSTS.iter().any(|h| {
                let rows = self.s.lan_outbox_list(h).unwrap();
                rows.iter().any(|o| songs_or_none(&o.raw).contains(&n))
            })
            || self
                .s
                .conn()
                .query_row(
                    "SELECT EXISTS(SELECT 1 FROM lan_like_notes WHERE song_id = ?1)",
                    [vid(n)],
                    |r| r.get::<_, bool>(0),
                )
                .unwrap();
        self.pcs[h].owner(n, want);
        if want {
            self.news[h].insert(n);
        } else {
            self.news[h].remove(&n);
        }
        self.wish.insert(n, None);
        self.told[n] = None;
        self.owners_word[h][n] = (!phone_knows).then_some(want);
        if self.taken[h][n].is_some() {
            self.taken[h][n] = Some(want);
        }
    }

    fn not_told(&mut self, songs: impl IntoIterator<Item = usize>) {
        for n in songs {
            self.told[n] = None;
            for taken in &mut self.taken {
                taken[n] = None;
            }
        }
    }

    /// The computer's list arrives, as the account's or as what it shares.
    fn refresh(&mut self, h: usize) {
        let s = &self.s;
        let likes = self.pcs[h].likes();
        let (revision, generation) = self.pcs[h].s.lan_library_seq_gen().unwrap();
        let applied = self.pcs[h].applied();
        let sync = s.lan_host_sync(HOSTS[h]).unwrap().unwrap();
        let account = sync.account_home && sync.mirror_scope == "account";
        let host = s.lan_host(HOSTS[h]).unwrap().unwrap();
        // The computer says "unchanged" when its counter is the one the phone has.
        if account
            && host.active_snapshot.is_some()
            && sync.library_gen == generation
            && host.catalog_revision == revision
        {
            s.lan_account_rebase(HOSTS[h], applied, &generation)
                .unwrap();
            return self.list_read(h, likes);
        }
        let snap = s.lan_mirror_begin(HOSTS[h]).unwrap();
        for (i, n) in likes.iter().enumerate() {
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
        if account {
            s.lan_account_activate(HOSTS[h], snap, revision, DEVICE, applied, &generation)
                .unwrap();
        } else {
            s.lan_mirror_activate(HOSTS[h], snap, revision, DEVICE)
                .unwrap();
        }
        self.list_read(h, likes);
    }

    fn list_read(&mut self, h: usize, likes: BTreeSet<usize>) {
        if std::mem::take(&mut self.unread[h]) {
            // The first list of a computer paired anew is news, not something that came back.
            for n in &likes {
                self.wish.insert(*n, None);
                self.told[*n] = None;
            }
        }
        // Whatever was said here meanwhile was said without knowing of these.
        for n in std::mem::take(&mut self.news[h]) {
            if likes.contains(&n) {
                self.wish.insert(n, None);
                self.told[n] = None;
            }
        }
        for n in 0..SONGS {
            if let Some(word) = self.owners_word[h][n].take() {
                let key = op_song(n).key();
                assert_eq!(
                    self.s.lan_effective_has_like(HOSTS[h], &key),
                    word,
                    "bilgisayarın sahibinin sözü, şarkı {n}"
                );
            }
        }
        let sync = self.s.lan_host_sync(HOSTS[h]).unwrap().unwrap();
        for n in 0..SONGS {
            if self.taken[h][n] == Some(true)
                && sync.account_home
                && sync.mirror_scope == "account"
                && likes.contains(&n)
            {
                assert!(
                    self.s.lan_effective_has_like(HOSTS[h], &op_song(n).key()),
                    "yeniden beğenildi, şarkı {n}\n{}\n{}",
                    self.trace.join("\n"),
                    self.rows()
                );
            }
        }
        self.list[h] = likes;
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
        let confirmed = self
            .s
            .lan_host_sync(HOSTS[host])
            .unwrap()
            .unwrap()
            .confirmed_seq;
        let batch = self
            .s
            .lan_outbox_take_batch(HOSTS[host], max, 1 << 20)
            .unwrap();
        if batch.is_empty() {
            return false;
        }
        let ids: Vec<String> = batch.iter().map(|o| o.op_id.clone()).collect();
        let open = self
            .s
            .lan_outbox_has_unconfirmed_sent(HOSTS[host], &ids)
            .unwrap();
        self.flight = Some(Flight {
            host,
            ops: batch.into_iter().map(|o| o.raw).collect(),
            acked_through: if open { 0 } else { confirmed },
        });
        true
    }

    /// The request reaches the computer or not, and its answer arrives in one of the ways it can.
    fn arrive(&mut self, kind: usize, rng: &mut Rng) {
        let Some(f) = self.flight.take() else { return };
        let host = HOSTS[f.host];
        let ids: Vec<String> = f.ops.iter().map(|o| o.op_id.clone()).collect();
        let about: Vec<usize> = f.ops.iter().flat_map(songs).collect();
        let (s, pc) = (&self.s, &self.pcs[f.host]);
        let later = |permanent: bool, unknown: bool| {
            s.lan_outbox_retry_later(host, &ids, permanent, unknown)
                .unwrap();
        };
        match kind {
            // No connection.
            0 => later(false, false),
            // Turned away at the door.
            1 => {
                pc.s.lan_set_device_edit(DEVICE, false).unwrap();
                let out = pc.take(f.acked_through, &f.ops);
                assert_eq!(out.error, Some(OpsError::EditsOff));
                pc.s.lan_set_device_edit(DEVICE, true).unwrap();
                s.lan_outbox_pause_refused(host, "edits_off", &ids).unwrap();
            }
            // Not understood (404 ...): given up after some tries.
            2 => {
                if self.hasty {
                    s.conn()
                        .execute(
                            "UPDATE lan_outbox SET attempts = 100 WHERE state = 'sending'",
                            [],
                        )
                        .unwrap();
                }
                later(true, false);
                self.not_told(about);
            }
            // Applied (all or a first part), the answer lost, unreadable, or the app killed.
            3..=5 => {
                let n = rng.below(ids.len() + 1);
                pc.take(f.acked_through, &f.ops[..n]);
                match kind {
                    3 => later(false, true),
                    4 => {
                        later(true, true);
                        self.not_told(about);
                    }
                    _ => {
                        s.lan_outbox_recover().unwrap();
                    }
                }
            }
            // Every op its own code, or (from 8 on) all taken; the results in any order.
            _ => {
                let mut refused = Vec::new();
                let mut results: Vec<OpResult> = Vec::new();
                for raw in &f.ops {
                    let id = &raw.op_id;
                    let known =
                        pc.s.conn()
                            .query_row(
                                "SELECT EXISTS(SELECT 1 FROM lan_op_log WHERE op_id = ?1)",
                                [id],
                                |r| r.get::<_, bool>(0),
                            )
                            .unwrap();
                    let not = |code| answer(id, OpStatus::NotProcessed, None, Some(code));
                    let code = if known || kind >= 8 { 9 } else { rng.below(9) };
                    results.push(match code {
                        0 => answer(id, OpStatus::Rejected, None, Some("quota")),
                        1 => answer(id, OpStatus::Rejected, None, Some("bad_op")),
                        2 => answer(id, OpStatus::Dropped, None, None),
                        3 => not("busy"),
                        4 => not("edits_off"),
                        5 => not("backup_quota_full"),
                        _ => pc
                            .take(f.acked_through, std::slice::from_ref(raw))
                            .results
                            .remove(0),
                    });
                    if code < 3 {
                        refused.extend(songs(raw));
                    }
                }
                for i in (1..results.len()).rev() {
                    results.swap(i, rng.below(i + 1));
                }
                let (revision, generation) = pc.s.lan_library_seq_gen().unwrap();
                let rows = s.lan_outbox_list(host).unwrap();
                let last_word = |raw: &RawOp| {
                    let n = songs(raw)[0];
                    let last = rows.iter().rfind(|o| songs_or_none(&o.raw).contains(&n));
                    last.is_some_and(|o| o.op_id == raw.op_id)
                };
                let last: Vec<&RawOp> = f.ops.iter().filter(|raw| last_word(raw)).collect();
                let done = s.lan_outbox_apply_response(
                    host,
                    &ids,
                    &results,
                    pc.applied(),
                    &generation,
                    revision,
                );
                assert!(done.is_ok(), "{done:?}");
                for n in &refused {
                    // (an older unlike of the song, taken later, does not count as this one)
                    self.asked[*n] = None;
                }
                self.not_told(refused);
                for raw in last {
                    let taken = results
                        .iter()
                        .any(|r| r.op_id == raw.op_id && r.status == OpStatus::Applied);
                    let n = songs(raw)[0];
                    // (not one the phone says once more, because the computer mixed up the order)
                    let settled = self
                        .s
                        .lan_outbox_list(host)
                        .unwrap()
                        .iter()
                        .any(|o| o.op_id == raw.op_id && o.state == "acked");
                    if taken
                        && raw.op["kind"] == "like_unset"
                        && settled
                        && self.asked[n] == Some(f.host)
                    {
                        self.taken[f.host][n] = Some(false);
                    }
                }
            }
        }
    }

    /// A request on its way lands (or a part of it, or nothing) before the pairing goes; one of
    /// an ended pairing is not taken later.
    fn forget_and_pair_again(&mut self, h: usize, rng: &mut Rng) {
        if let Some(f) = self.flight.take_if(|f| f.host == h) {
            let n = rng.below(f.ops.len() + 1);
            self.pcs[h].take(f.acked_through, &f.ops[..n]);
        }
        self.not_told(0..SONGS);
        self.owners_word[h] = [None; SONGS];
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
                    if self.hasty && self.trace.len().is_multiple_of(3) {
                        self.check("yanıt");
                        self.owners_like_again();
                    }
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
                self.not_told(0..SONGS);
                let k = self
                    .home()
                    .map(|h| self.s.lan_outbox_discard_unsent(HOSTS[h]).unwrap());
                format!("bekleyenleri sil: {k:?}")
            }
            88 => {
                if self.home() != Some(h) {
                    self.not_told(0..SONGS);
                }
                self.s.lan_set_account_home(HOSTS[h]).unwrap();
                format!("ev {h}")
            }
            89 => {
                let moved = self
                    .s
                    .lan_set_account_home_if_unproven(HOSTS[h], HOSTS[1 - h])
                    .unwrap();
                if moved {
                    self.not_told(0..SONGS);
                }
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
            92 => {
                self.pass(120);
                if let Some(h) = self.home().filter(|_| self.hasty) {
                    self.s.lan_outbox_retry_failed(HOSTS[h]).unwrap();
                }
                "bekle".into()
            }
            93 | 94 => {
                let want = rng.below(2) == 0;
                self.owner(h, n, want);
                format!(
                    "bilgisayar {h}: {} {n}",
                    if want { "beğen" } else { "kaldır" }
                )
            }
            95 => {
                self.give_up_waiting(rng);
                self.upkeep(2 * 86_400);
                "iki gün".into()
            }
            96 => {
                self.give_up_waiting(rng);
                self.upkeep(8 * 86_400);
                "sekiz gün".into()
            }
            97 => {
                // The computer's account counts anew (a restored database): the phone sends again
                // what it still has.
                self.pcs[h].s.lan_regen_library_gen().unwrap();
                self.taken[h] = Default::default();
                format!("yeni kuşak {h}")
            }
            98 => {
                self.takes_ops[h] = !self.takes_ops[h];
                self.fill(h, rng.below(2) == 0)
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

    /// The outbox has no room (one huge failed row stands for thousands), or has it again.
    fn fill(&self, h: usize, full: bool) -> String {
        let conn = self.s.conn();
        conn.execute("DELETE FROM lan_outbox WHERE op_id = 'dolu'", [])
            .unwrap();
        if full {
            conn.execute(
                "INSERT INTO lan_outbox (host_id, op_id, kind, payload_json, created_at_ms, state,
                                         last_error)
                 VALUES (?1, 'dolu', 'entries_add', printf('%.*c', 4194304, 'x'), ?2, 'failed',
                         'bad_op')",
                params![HOSTS[h], self.now.load(Ordering::SeqCst) * 1000],
            )
            .unwrap();
        }
        format!("dolu {h}: {full}, işlem bilir: {:?}", self.takes_ops)
    }

    /// No request is on its way for days: it landed, or a part of it, and nobody hears of it.
    fn give_up_waiting(&mut self, rng: &mut Rng) {
        self.arrive(3 + rng.below(3), rng);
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
        // The pages and the automatic downloads see the same likes as the heart.
        let mut listed: BTreeSet<String> =
            self.s.liked().unwrap().into_iter().map(|t| t.id).collect();
        for h in HOSTS {
            for json in self.s.lan_effective_likes(h, 100).unwrap() {
                listed.extend(crate::lan_outbox::yt_track(&json).map(|t| t.id));
            }
        }
        for n in 0..SONGS {
            let heart = self.heart(n);
            let trace = || format!("şarkı {n}\n{}", self.trace.join("\n"));
            assert_eq!(
                listed.contains(&vid(n)),
                heart,
                "liste ve kalp: {}",
                trace()
            );
            let (here, computer) = self.s.shown_as_liked(&track(n)).unwrap();
            assert_eq!(here || computer, heart, "indirme ve kalp: {}", trace());
        }
        for (n, wish) in &self.wish {
            let Some(wish) = *wish else { continue };
            let heart = self.heart(*n);
            if heart != wish {
                panic!(
                    "şarkı {n}: istenen {wish}, görünen {heart}\n{}\n{}",
                    self.trace.join("\n"),
                    self.rows()
                );
            }
        }
    }

    /// The outbox and the notes, for a failure.
    fn rows(&self) -> String {
        let mut rows: Vec<String> = HOSTS
            .iter()
            .flat_map(|h| self.s.lan_outbox_list(h).unwrap())
            .filter(|o| o.op_id != "dolu")
            .map(|o| {
                format!(
                    "{} {} {} {:?} {:?} {}",
                    o.seq, o.kind, o.state, o.last_error, o.acked_host_seq, o.raw.op
                )
            })
            .collect();
        let conn = self.s.conn();
        let mut notes = conn
            .prepare("SELECT host_id || ' ' || song_id || ' ' || hidden || ' ' || COALESCE(hidden_from, '-') FROM lan_like_notes")
            .unwrap();
        rows.extend(
            notes
                .query_map([], |r| r.get::<_, String>(0))
                .unwrap()
                .flatten(),
        );
        rows.join("\n")
    }

    /// Whatever hid a song before the computer took the unlike of it is over: its owner likes it
    /// again, and the phone shows that.
    fn owners_like_again(&mut self) {
        for h in 0..2 {
            for n in 0..SONGS {
                if self.taken[h][n].is_some() {
                    self.owner(h, n, true);
                }
            }
            self.refresh(h);
            self.check(&format!("son: yeniden beğenildi {h}"));
        }
    }

    /// Everything comes right again: permission, connection, answers, lists, time.
    fn settle(&mut self, rng: &mut Rng) {
        self.s.lan_outbox_recover().unwrap();
        self.flight = None;
        self.fill(0, false);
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
            if self.hasty && round == 0 {
                self.owners_like_again();
            }
            for h in 0..2 {
                self.refresh(h);
                self.check(&format!("son: liste {h} ({round})"));
            }
        }
        if let Some(h) = self.home() {
            assert!(!self.s.lan_outbox_has_active(HOSTS[h]), "kuyruk boşalmadı");
            // Delivered: the computer itself has the user's last word, too.
            for n in 0..SONGS {
                if let Some(wish) = self.wish[&n]
                    && self.told[n] == Some(h)
                {
                    assert_eq!(
                        self.pcs[h].likes().contains(&n),
                        wish,
                        "bilgisayarın son hâli, şarkı {n}\n{}",
                        self.trace.join("\n")
                    );
                }
            }
        }
    }
}

/// Seeds that found a fault once.
const FOUND: [u64; 4] = [151, 12812, 21298, 81914];

fn run(seed: u64, steps: usize) {
    let mut rng = Rng(seed);
    let mut w = World::new(&mut rng);
    // (the first seeds that found a fault keep their meaning)
    w.hasty = seed.is_multiple_of(2) && !FOUND[..3].contains(&seed);
    w.trace.push(format!("tohum {seed}"));
    for _ in 0..steps {
        w.step(&mut rng);
    }
    w.settle(&mut rng);
    w.owners_like_again();
}

fn quiet(rng: u64) -> World {
    let mut w = World::new(&mut Rng(rng));
    w.takes_ops = [true; 2];
    for h in 0..2 {
        for n in 0..SONGS {
            w.pcs[h].owner(n, false);
        }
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
        assert_eq!(
            w.pcs[0].likes(),
            BTreeSet::from([1]),
            "gönderilmişti: {sent}"
        );
    }
}

/// The automatic downloads of a phone look at every like it shows: its own, the computers' and
/// the ones on their way; not at a hidden one. A desktop looks at its own only.
#[test]
fn automatic_downloads_see_every_like_the_phone_shows() {
    let songs = |s: &Store| -> Vec<String> {
        let mut v: Vec<String> = s
            .auto_download_candidates("ytmusic", 50)
            .unwrap()
            .into_iter()
            .map(|c| c.track.id)
            .collect();
        v.sort();
        v
    };
    let mut w = quiet(1);
    w.s.set(crate::auto_download::AUTO_LIKED_KEY, &true)
        .unwrap();
    w.s.set(crate::auto_download::AUTO_FREQUENT_KEY, &false)
        .unwrap();
    w.s.lan_set_account_home(HOSTS[0]).unwrap();
    assert!(songs(&w.s).is_empty());
    // Liked on the phone (only queued for the computer), on the computer, and here before.
    w.tap(0, true);
    assert_eq!(songs(&w.s), [vid(0)]);
    w.pcs[1].owner(1, true);
    w.refresh(1);
    w.s.like(&track(2)).unwrap();
    assert_eq!(songs(&w.s), [vid(0), vid(1), vid(2)]);
    assert!(w.s.auto_download_eligible(&track(0)));
    assert!(w.s.auto_download_enqueue(&track(1)).unwrap());
    assert_eq!(w.s.auto_download_drop_ineligible().unwrap(), 0);
    // Unliked: a request that has not started goes, what the user downloaded stays.
    w.s.download_enqueue(&track(0)).unwrap();
    w.tap(0, false);
    assert!(!w.s.auto_download_eligible(&track(0)));
    assert_eq!(w.s.auto_download_drop_ineligible().unwrap(), 0);
    assert!(w.s.download_get("ytmusic", &vid(0)).is_some());
    // The other computer's like is hidden here once the song is unliked on the phone.
    w.s.like(&track(1)).unwrap();
    w.tap(1, false);
    assert_eq!(w.s.auto_download_drop_ineligible().unwrap(), 1);
    assert_eq!(songs(&w.s), [vid(2)]);
    let desktop = w.s.clone().with_phone(false);
    w.pcs[1].owner(3, true);
    w.refresh(1);
    assert_eq!(songs(&w.s), [vid(2), vid(3)]);
    let _ = desktop;
}

/// A downloaded liked collection gains the phone's own likes as ordinary downloads, in portions.
/// Songs only the computer likes are automatic ones (the quota is theirs), never of this kind.
#[test]
fn a_followed_liked_collection_takes_own_likes_and_leaves_the_computers_to_the_quota() {
    use crate::downloads::{CollectionKind, LIKED_PORTION};
    let mut w = quiet(1);
    let portion = usize::try_from(LIKED_PORTION).unwrap();
    w.s.set(crate::auto_download::AUTO_FREQUENT_KEY, &false)
        .unwrap();
    // Before the pairing said anything: 107 own likes, the collection follows.
    for n in 1000..1000 + portion * 2 + 7 {
        w.s.like(&track(n)).unwrap();
    }
    w.s.download_collection_add(CollectionKind::Liked, "liked", "Beğenilenler", &[])
        .unwrap();
    big_mirror(&w.s, HOSTS[1], 2000);
    let take = |s: &Store| -> Vec<String> {
        let mut ids = Vec::new();
        for p in s.auto_collections_pending("ytmusic").unwrap() {
            let added = s
                .download_collection_extend(p.kind, &p.id, &p.title, &p.tracks)
                .unwrap();
            assert_eq!(added.len(), p.tracks.len());
            ids.extend(added.into_iter().map(|t| t.id));
        }
        ids
    };
    let mut sizes = Vec::new();
    loop {
        let added = take(&w.s);
        if added.is_empty() {
            break;
        }
        sizes.push(added.len());
        assert!(take(&w.s).is_empty() || added.len() < portion);
        w.s.conn()
            .execute("UPDATE downloads SET state = 'done'", [])
            .unwrap();
    }
    assert_eq!(sizes, [portion, portion, 7]);
    // The rest are candidates for the quota, although "download liked songs" is off.
    assert!(w.s.auto_sources_enabled());
    let candidates = |s: &Store| s.auto_download_candidates("ytmusic", 5000).unwrap().len();
    assert_eq!(candidates(&w.s), 2000 - (portion * 2 + 7));
    assert!(w.s.auto_download_eligible(&track(3)));
    // A heart on the phone is the phone's own like, although it is written down at the computer
    // only; sent or not.
    w.s.lan_set_account_home(HOSTS[0]).unwrap();
    w.hello(0, true);
    let like = |s: &Store, n: usize| {
        assert_eq!(
            s.phone_set_like(&track(n), true, &hosts(n)).unwrap(),
            LikeOutcome::Account
        );
    };
    like(&w.s, 5000);
    assert_eq!(take(&w.s), [vid(5000)]);
    like(&w.s, 5001);
    assert!(w.send(9));
    w.arrive(9, &mut Rng(1));
    w.refresh(0);
    assert!(w.s.lan_outbox_list(HOSTS[0]).unwrap().is_empty());
    assert_eq!(take(&w.s), [vid(5001)]);
    // An automatic one that waits goes when the list is not followed any more, or not downloaded.
    assert!(w.s.auto_download_enqueue(&track(4)).unwrap());
    assert_eq!(w.s.auto_download_drop_ineligible().unwrap(), 0);
    assert_eq!(
        w.s.auto_downloads_of_computer_likes().unwrap()[0].id,
        vid(4)
    );
    w.s.set_download_collection_auto(CollectionKind::Liked, "liked", false)
        .unwrap();
    assert!(!w.s.auto_download_eligible(&track(4)));
    assert_eq!(w.s.auto_download_drop_ineligible().unwrap(), 1);
    assert_eq!(candidates(&w.s), 0);
    // A desktop never looks at the computers' likes.
    w.s.set_download_collection_auto(CollectionKind::Liked, "liked", true)
        .unwrap();
    let desktop = w.s.clone().with_phone(false);
    assert_eq!(candidates(&desktop), 0);
    assert!(!desktop.auto_sources_enabled());
}

/// Too many tries, the song is hidden; tried again, the computer takes the unlike after all: what
/// its owner does with the song from then on counts here. Unless the phone said more meanwhile.
#[test]
fn an_unlike_taken_after_giving_up_hides_the_song_no_longer() {
    for unliked_again in [false, true] {
        let mut rng = Rng(3);
        let mut w = quiet(1);
        w.s.lan_set_account_home(HOSTS[0]).unwrap();
        w.hello(0, true);
        w.pcs[0].owner(1, true);
        w.refresh(0);
        w.wish.insert(1, Some(true));
        w.tap(1, false);
        while w.s.lan_outbox_list(HOSTS[0]).unwrap()[0].state != "failed" {
            w.pass(86_400);
            assert!(w.send(9));
            w.arrive(2, &mut rng);
            w.check("anlaşılmadı");
        }
        if unliked_again {
            // Liked there and unliked here, where that computer cannot be told.
            let deaf = hosts_with(1, [false; 2]);
            w.s.lan_set_account_home(HOSTS[1]).unwrap();
            w.s.like(&track(1)).unwrap();
            w.s.phone_set_like(&track(1), false, &deaf).unwrap();
            w.s.lan_set_account_home(HOSTS[0]).unwrap();
        }
        w.s.lan_outbox_retry_failed(HOSTS[0]).unwrap();
        let sent = w.send(9);
        assert_eq!(sent, !unliked_again);
        w.arrive(9, &mut rng);
        w.check("sonunda alındı");
        w.refresh(0);
        w.pcs[0].owner(1, true);
        w.refresh(0);
        assert_eq!(w.heart(1), !unliked_again);
    }
}

/// Random sequences of everything that can happen to a like. After every single step the heart
/// is the user's last word; at the end, with everything working again, it still is.
///
/// The seeds are fixed: 1 to 100, and every other one that found a fault. A longer
/// search by hand: `FLOWY_MODEL_SEEDS=1000-20000`.
#[test]
fn the_heart_is_always_the_users_last_word() {
    let asked = std::env::var("FLOWY_MODEL_SEEDS").ok().and_then(|v| {
        let (a, b) = v.split_once('-')?;
        Some((a.parse().ok()?, b.parse().ok()?))
    });
    let (first, last): (u64, u64) = asked.unwrap_or((1, 100));
    for seed in (first..=last).chain(FOUND) {
        run(seed, 60);
    }
}

/// By hand (release build, `--ignored --nocapture`): what 50 000 likes of a computer and 100
/// waiting ops cost, and how long somebody else waits for the connection meanwhile.
#[test]
#[ignore]
fn time_of_a_big_library() {
    let w = quiet(1);
    w.s.lan_set_account_home(HOSTS[0]).unwrap();
    big_mirror(&w.s, HOSTS[0], 50_000);
    let seen = hosts_of(100);
    let time = |what: &str, run: &dyn Fn()| {
        let (stop, other) = (Arc::new(AtomicI64::new(0)), w.s.clone());
        let stopped = stop.clone();
        let waiting = std::thread::spawn(move || {
            let mut worst = std::time::Duration::ZERO;
            while stopped.load(Ordering::SeqCst) == 0 {
                let t = std::time::Instant::now();
                drop(other.conn());
                worst = worst.max(t.elapsed());
                std::thread::sleep(std::time::Duration::from_micros(200));
            }
            worst.as_secs_f64() * 1000.0
        });
        let mut ms: Vec<f64> = (0..3)
            .map(|_| {
                let t = std::time::Instant::now();
                run();
                t.elapsed().as_secs_f64() * 1000.0
            })
            .collect();
        ms.sort_by(f64::total_cmp);
        stop.store(1, Ordering::SeqCst);
        let worst = waiting.join().unwrap();
        println!("{what}: {:.1} ms, en uzun kilit {worst:.1} ms", ms[1]);
    };
    for n in seen {
        w.s.phone_set_like(&track(n), true, &hosts(n)).unwrap();
    }
    time("sayfa (lan_effective_likes)", &|| {
        w.s.lan_effective_likes(HOSTS[0], 50_000).unwrap();
    });
    let n = std::cell::Cell::new(60_100);
    time(
        "bir yeni beğeni + indirme taraması, otomatik kapalı",
        &|| {
            w.s.phone_set_like(&track(n.get()), true, &hosts(n.get()))
                .unwrap();
            n.set(n.get() + 1);
            w.s.auto_download_drop_ineligible().unwrap();
        },
    );
    w.s.set(crate::auto_download::AUTO_LIKED_KEY, &true)
        .unwrap();
    time(
        "bir yeni beğeni + indirme taraması, otomatik açık",
        &|| {
            w.s.phone_set_like(&track(n.get()), true, &hosts(n.get()))
                .unwrap();
            n.set(n.get() + 1);
            w.s.auto_download_drop_ineligible().unwrap();
        },
    );
}

fn hosts_of(n: usize) -> std::ops::Range<usize> {
    60_000..60_000 + n
}

/// The computer's list, written straight as a mirror: songs `0..n`.
fn big_mirror(s: &Store, host: &str, n: usize) {
    let snap = s.lan_mirror_begin(host).unwrap();
    for n in 0..n {
        let json = serde_json::to_string(&LanEntry::Ref {
            provider: "ytmusic".into(),
            id: vid(n),
            title: "t".into(),
            artists: vec!["Bir Sanatçı".into()],
            album: Some("Bir Albüm".into()),
            duration_ms: Some(200_000),
        })
        .unwrap();
        s.lan_mirror_put_like(host, snap, n as i64, &json).unwrap();
    }
    s.lan_mirror_activate(host, snap, 9, DEVICE).unwrap();
}
