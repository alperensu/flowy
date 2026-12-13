use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicI64, Ordering};
use std::time::Instant;

use flowy_store::{
    EndedReason, ListenArtist, ListenEvent, LocalDate, PersonalityDetail, PersonalityKind,
    STATS_ENABLED_KEY, StatsRange, Store,
};

const MIN: u64 = 60_000;
const HOUR: i64 = 3_600_000;
const DAY: i64 = 86_400_000;

fn days_from_civil(y: i64, m: i64, d: i64) -> i64 {
    let y = if m <= 2 { y - 1 } else { y };
    let era = y.div_euclid(400);
    let yoe = y - era * 400;
    let mp = if m > 2 { m - 3 } else { m + 9 };
    let doy = (153 * mp + 2) / 5 + d - 1;
    let doe = yoe * 365 + yoe / 4 - yoe / 100 + doy;
    era * 146_097 + doe - 719_468
}

/// Unix ms for a UTC date-time.
fn utc(y: i64, m: i64, d: i64, h: i64, min: i64) -> i64 {
    days_from_civil(y, m, d) * DAY + h * HOUR + min * 60_000
}

/// Unix ms for a local date-time at `off` minutes east of UTC.
fn local(y: i64, m: i64, d: i64, h: i64, min: i64, off: i32) -> i64 {
    utc(y, m, d, h, min) - off as i64 * 60_000
}

fn date(y: i32, m: u8, d: u8) -> LocalDate {
    LocalDate {
        year: y,
        month: m,
        day: d,
    }
}

/// A store whose clock (unix seconds) can be moved.
fn store_at(now_ms: i64) -> (Store, Arc<AtomicI64>) {
    let now = Arc::new(AtomicI64::new(now_ms / 1000));
    let n = now.clone();
    let s = Store::open_in_memory()
        .unwrap()
        .with_clock(Arc::new(move || n.load(Ordering::SeqCst)));
    (s, now)
}

struct E {
    track: String,
    artists: Vec<(Option<String>, String)>,
    album: Option<String>,
    listened: u64,
    at: i64,
    reason: EndedReason,
    off: i32,
    dur: Option<u64>,
}

fn e(track: &str, artist: &str, listened: u64, at: i64) -> E {
    E {
        track: track.into(),
        artists: vec![(None, artist.into())],
        album: None,
        listened,
        at,
        reason: EndedReason::Completed,
        off: 180,
        dur: Some(200_000),
    }
}

impl E {
    fn reason(mut self, r: EndedReason) -> E {
        self.reason = r;
        self
    }
    fn off(mut self, o: i32) -> E {
        self.off = o;
        self
    }
    fn dur(mut self, d: Option<u64>) -> E {
        self.dur = d;
        self
    }
    fn album(mut self, a: &str) -> E {
        self.album = Some(a.into());
        self
    }
    fn build(self) -> ListenEvent {
        ListenEvent {
            provider: "ytmusic".into(),
            title: format!("Şarkı {}", self.track),
            track_id: self.track,
            artists: self
                .artists
                .into_iter()
                .map(|(id, name)| ListenArtist { id, name })
                .collect(),
            album_name: self.album.as_ref().map(|a| format!("Albüm {a}")),
            album_id: self.album,
            duration_ms: self.dur,
            listened_ms: self.listened,
            started_at_ms: self.at,
            ended_reason: self.reason,
            utc_offset_min: self.off,
        }
    }
}

fn rec(s: &Store, ev: E) -> bool {
    s.record_listen(ev.build()).unwrap()
}

const NOW: fn() -> i64 = || utc(2026, 12, 12, 12, 0);

#[test]
fn artist_page_counts_recent_plays_and_ranks_all_retained_tracks() {
    let (s, _) = store_at(NOW());
    let artist = "Örnek";
    let mut other = e("other", artist, MIN, NOW() - DAY);
    other.artists[0].0 = Some("other-id".into());
    assert!(rec(&s, other));
    let mut match_by_id = e("recent", "Yeni ad", MIN, NOW() - DAY);
    match_by_id.artists[0].0 = Some("artist-id".into());
    match_by_id.artists.push((None, artist.into()));
    assert!(rec(&s, match_by_id));
    assert!(rec(&s, e("skip", artist, 10_000, NOW() - 2 * DAY)));
    for days in [40, 41] {
        assert!(rec(&s, e("old", artist, MIN, NOW() - days * DAY)));
    }
    // Older than retention: only listen_artist_first remembers this credit.
    let first = utc(2018, 1, 1, 22, 30);
    s.import_listen_events(
        [e("expired", artist, MIN, first).build()],
        180,
        |_| {},
        &AtomicBool::new(false),
    )
    .unwrap();
    let stats = s
        .artist_listening_stats("ytmusic", "artist-id", artist, 180)
        .unwrap();
    assert_eq!(stats.plays_last_30_days, 1);
    assert_eq!(stats.top_track.as_deref(), Some("Şarkı old"));
    assert_eq!(stats.first_listen, Some(date(2018, 1, 2)));
    assert_eq!(
        s.artist_listening_stats("ytmusic", "missing", "Yok", 180)
            .unwrap(),
        Default::default()
    );
}

#[test]
fn counting_rules_skip_rate_and_min_length() {
    let (s, _) = store_at(NOW());
    let t = utc(2026, 12, 10, 10, 0);
    assert!(!rec(&s, e("a", "A", 4_999, t)), "under 5 s is ignored");
    assert!(rec(&s, e("a", "A", 10_000, t).reason(EndedReason::Skipped)));
    assert!(rec(&s, e("b", "A", 40_000, t).reason(EndedReason::Skipped)));
    // Completed counts only after half of the track (no seek-to-end plays).
    assert!(rec(&s, e("c", "A", 10_000, t).dur(Some(20_000))));
    assert!(rec(&s, e("f", "A", 10_000, t))); // 10 s of 200 s: not counted
    // Implausible clocks: more than a day in the future is rejected.
    assert!(!rec(&s, e("g", "A", 60_000, NOW() + 2 * DAY)));
    assert!(rec(&s, e("d", "A", 20_000, t).reason(EndedReason::Stopped)));
    assert!(rec(&s, e("e", "A", 29_999, t).reason(EndedReason::Error)));
    assert_eq!(s.listen_event_count().unwrap(), 6);
    // The same (track, start) again is not stored twice.
    assert!(!rec(
        &s,
        e("b", "A", 40_000, t).reason(EndedReason::Skipped)
    ));

    let st = s.listening_stats(StatsRange::all_time(NOW(), 180)).unwrap();
    assert_eq!(st.total_events, 6);
    assert_eq!(st.counted_plays, 2); // b (>= 30 s) and c (completed, half heard)
    assert_eq!(st.skipped, 1); // only a; b was skipped after it counted
    assert!((st.skip_rate - 1.0 / 6.0).abs() < 1e-9);
    assert_eq!(st.total_listened_ms, 119_999);
    assert_eq!(st.distinct_tracks, 2);
    assert_eq!(st.comparison, None, "all time has nothing to compare with");
}

#[test]
fn disabled_stats_record_nothing() {
    let (s, _) = store_at(NOW());
    s.set(STATS_ENABLED_KEY, &false).unwrap();
    assert!(!s.stats_enabled());
    assert!(!rec(&s, e("a", "A", 60_000, utc(2026, 12, 10, 10, 0))));
    assert_eq!(s.listen_event_count().unwrap(), 0);
    s.set(STATS_ENABLED_KEY, &true).unwrap();
    assert!(rec(&s, e("a", "A", 60_000, utc(2026, 12, 10, 10, 0))));
}

#[test]
fn buckets_by_the_offset_stored_with_each_event() {
    let (s, _) = store_at(NOW());
    // Same UTC instant: Monday 2026-12-07 21:30 UTC.
    let t = utc(2026, 12, 7, 21, 30);
    rec(&s, e("a", "A", 10 * MIN, t).off(180)); // Tue 00:30 local
    rec(&s, e("b", "A", 20 * MIN, t).off(120)); // Mon 23:30 local (DST-like shift)
    rec(&s, e("c", "A", 30 * MIN, t).off(-300)); // Mon 16:30 local
    let st = s
        .listening_stats(StatsRange::new(utc(2026, 12, 1, 0, 0), NOW(), 180))
        .unwrap();
    assert_eq!(st.heatmap_minutes[1][0], 10);
    assert_eq!(st.heatmap_minutes[0][23], 20);
    assert_eq!(st.heatmap_minutes[0][16], 30);
    let total: u32 = st.heatmap_minutes.iter().flatten().sum();
    assert_eq!(total, 60);
    let mon = st
        .daily
        .iter()
        .find(|d| d.date == date(2026, 12, 7))
        .unwrap();
    let tue = st
        .daily
        .iter()
        .find(|d| d.date == date(2026, 12, 8))
        .unwrap();
    assert_eq!((mon.minutes, tue.minutes), (50, 10));
    // The daily series is contiguous from the range start to today.
    assert_eq!(st.daily.first().unwrap().date, date(2026, 12, 1));
    assert_eq!(st.daily.last().unwrap().date, date(2026, 12, 12));
    assert_eq!(st.daily.len(), 12);
    assert_eq!(st.peak_day.as_ref().unwrap().date, date(2026, 12, 7));
}

#[test]
fn preset_ranges_use_local_calendar_and_monday_weeks() {
    let off = 180;
    // Sunday 2026-12-13 12:00 local.
    let now = local(2026, 12, 13, 12, 0, off);
    let w = StatsRange::this_week(now, off);
    assert_eq!(w.start_ms, local(2026, 12, 7, 0, 0, off));
    assert_eq!(w.end_ms, now + 1);
    // Monday 00:10 local starts a new week.
    let now2 = local(2026, 12, 14, 0, 10, off);
    assert_eq!(
        StatsRange::this_week(now2, off).start_ms,
        local(2026, 12, 14, 0, 0, off)
    );
    // Sunday 23:59 UTC is already Monday 02:59 in UTC+3.
    let now3 = utc(2026, 12, 13, 23, 59);
    assert_eq!(
        StatsRange::this_week(now3, off).start_ms,
        local(2026, 12, 14, 0, 0, off)
    );
    assert_eq!(
        StatsRange::this_week(now3, 0).start_ms,
        utc(2026, 12, 7, 0, 0)
    );
    assert_eq!(
        StatsRange::this_month(now, off).start_ms,
        local(2026, 12, 1, 0, 0, off)
    );
    assert_eq!(
        StatsRange::this_year(now, off).start_ms,
        local(2026, 1, 1, 0, 0, off)
    );
    assert_eq!(
        StatsRange::last_7_days(now, off).start_ms,
        local(2026, 12, 7, 0, 0, off)
    );
    assert_eq!(
        StatsRange::last_30_days(now, off).start_ms,
        local(2026, 11, 14, 0, 0, off)
    );
    let y = StatsRange::year(2026, off);
    assert_eq!(
        (y.start_ms, y.end_ms),
        (local(2026, 1, 1, 0, 0, off), local(2027, 1, 1, 0, 0, off))
    );
    assert_eq!(StatsRange::all_time(now, off).start_ms, 0);
    // Rolling ranges compare with the equal span right before.
    let l7 = StatsRange::last_7_days(now, off);
    let p = l7.previous().unwrap();
    assert_eq!(p.end_ms, l7.start_ms);
    assert_eq!(p.end_ms - p.start_ms, l7.end_ms - l7.start_ms);
}

#[test]
fn calendar_ranges_compare_with_the_same_span_of_the_previous_period() {
    let off = 180;
    // Wednesday 2026-12-09 12:00: Mon..Wed noon vs last Mon..Wed noon.
    let now = local(2026, 12, 9, 12, 0, off);
    let p = StatsRange::this_week(now, off).previous().unwrap();
    assert_eq!(p.start_ms, local(2026, 11, 30, 0, 0, off));
    assert_eq!(p.end_ms, now + 1 - 7 * DAY);
    // 15 March noon vs 1..15 February noon.
    let now = local(2027, 3, 15, 12, 0, off);
    let p = StatsRange::this_month(now, off).previous().unwrap();
    assert_eq!(p.start_ms, local(2027, 2, 1, 0, 0, off));
    assert_eq!(p.end_ms, local(2027, 2, 15, 12, 0, off) + 1);
    // 31 March: February is shorter, so its whole month (clamped).
    let now = local(2027, 3, 31, 12, 0, off);
    let p = StatsRange::this_month(now, off).previous().unwrap();
    assert_eq!(
        (p.start_ms, p.end_ms),
        (local(2027, 2, 1, 0, 0, off), local(2027, 3, 1, 0, 0, off))
    );
    // January compares with December of the previous year.
    let now = local(2027, 1, 10, 8, 0, off);
    let p = StatsRange::this_month(now, off).previous().unwrap();
    assert_eq!(p.start_ms, local(2026, 12, 1, 0, 0, off));
    // This year vs the same span of last year; a full year vs the previous year.
    let now = local(2026, 6, 1, 0, 0, off);
    let p = StatsRange::this_year(now, off).previous().unwrap();
    assert_eq!(p.start_ms, local(2025, 1, 1, 0, 0, off));
    assert_eq!(p.end_ms, local(2025, 6, 1, 0, 0, off) + 1);
    let p = StatsRange::year(2025, off).previous().unwrap();
    assert_eq!(
        (p.start_ms, p.end_ms),
        (local(2024, 1, 1, 0, 0, off), local(2025, 1, 1, 0, 0, off))
    );
}

fn import(s: &Store, events: Vec<ListenEvent>) -> flowy_store::ImportStats {
    s.import_listen_events(events, 180, |_| {}, &AtomicBool::new(false))
        .unwrap()
}

#[test]
fn import_dedupes_caps_and_remembers_old_artists() {
    let now = NOW();
    let (s, _) = store_at(now);
    let mut long = e("long", "Uzun", 3 * MIN, utc(2026, 3, 1, 10, 0)).build();
    long.title = "x".repeat(500);
    long.listened_ms = 10 * 86_400_000; // clamped to a day
    let mut unknown = e("tz", "Saat", 3 * MIN, utc(2026, 3, 2, 21, 30)).build();
    unknown.utc_offset_min = flowy_store::UNKNOWN_OFFSET;
    let batch = vec![
        long,
        unknown,
        e("old", "Eskimiş", 3 * MIN, now - 6 * 365 * DAY).build(),
        e("short", "Kısa", 2_000, utc(2026, 3, 3, 10, 0)).build(),
    ];
    let st = import(&s, batch.clone());
    assert_eq!(
        (st.read, st.inserted, st.too_old, st.ignored, st.duplicates),
        (4, 2, 1, 1, 0)
    );
    // Re-import adds nothing and stats do not double.
    let again = import(&s, batch);
    assert_eq!((again.inserted, again.duplicates), (0, 2));
    assert_eq!(s.listen_event_count().unwrap(), 2);

    let all = s.listening_stats(StatsRange::all_time(now, 180)).unwrap();
    let t = all
        .top_tracks
        .iter()
        .find(|t| t.track_id == "long")
        .unwrap();
    assert_eq!(t.title.chars().count(), 200);
    assert_eq!(t.listened_ms, 86_400_000);
    // Unknown offset got the fallback (+180): 21:30 UTC is Tuesday 00:30 local.
    assert_eq!(all.heatmap_minutes[1][0], 3);

    // The artist from the dropped (too old) listen is not "new" this year.
    rec(&s, e("old2", "Eskimiş", 3 * MIN, utc(2026, 12, 1, 10, 0)));
    let y = s.listening_stats(StatsRange::this_year(now, 180)).unwrap();
    assert!(y.new_artists.iter().all(|a| a.name != "Eskimiş"));
    assert!(y.new_artists.iter().any(|a| a.name == "Uzun"));
}

#[test]
fn import_is_refused_when_stats_are_off_and_can_be_cancelled() {
    let (s, _) = store_at(NOW());
    s.set(STATS_ENABLED_KEY, &false).unwrap();
    let err = s
        .import_listen_events(Vec::new(), 180, |_| {}, &AtomicBool::new(false))
        .unwrap_err();
    assert_eq!(
        err.to_string(),
        "İstatistikler kapalı; içe aktarmak için aç"
    );
    s.set(STATS_ENABLED_KEY, &true).unwrap();

    let events: Vec<ListenEvent> = (0..12_000i64)
        .map(|i| {
            e(
                &format!("t{i}"),
                "A",
                MIN,
                utc(2026, 5, 1, 0, 0) + i * 60_000,
            )
            .build()
        })
        .collect();
    let cancel = AtomicBool::new(false);
    let mut calls = 0;
    let st = s
        .import_listen_events(
            events,
            180,
            |p| {
                calls += 1;
                assert_eq!(p.read, 5_000);
                cancel.store(true, Ordering::SeqCst);
            },
            &cancel,
        )
        .unwrap();
    assert_eq!(calls, 1);
    assert!(st.cancelled);
    assert_eq!(st.inserted, 5_000);
    assert_eq!(s.listen_event_count().unwrap(), 5_000);
}

/// A writer that uses the store while it is being written to.
struct ReentrantWriter<'a> {
    store: &'a Store,
    out: Vec<u8>,
    calls: usize,
}

impl std::io::Write for ReentrantWriter<'_> {
    fn write(&mut self, buf: &[u8]) -> std::io::Result<usize> {
        if self.calls.is_multiple_of(1000) {
            // Deadlocks if the export holds the store lock while writing.
            self.store.listen_event_count().unwrap();
        }
        self.calls += 1;
        self.out.extend_from_slice(buf);
        Ok(buf.len())
    }
    fn flush(&mut self) -> std::io::Result<()> {
        Ok(())
    }
}

#[test]
fn export_pages_without_holding_the_store_lock() {
    let (s, _) = store_at(NOW());
    let events: Vec<ListenEvent> = (0..4_500i64)
        .rev()
        .map(|i| {
            e(
                &format!("t{i}"),
                "A",
                MIN,
                utc(2026, 5, 1, 0, 0) + (i / 2) * 60_000,
            )
            .build()
        })
        .collect();
    import(&s, events);
    let mut w = ReentrantWriter {
        store: &s,
        out: Vec::new(),
        calls: 0,
    };
    assert_eq!(s.export_listen_events_csv(&mut w).unwrap(), 4_500);
    let csv = String::from_utf8(w.out).unwrap();
    let starts: Vec<i64> = csv
        .lines()
        .skip(1)
        .map(|l| l.split(',').nth(9).unwrap().parse().unwrap())
        .collect();
    assert_eq!(starts.len(), 4_500);
    assert!(starts.windows(2).all(|p| p[0] <= p[1]), "chronological");
    let mut json = Vec::new();
    assert_eq!(s.export_listen_events_json(&mut json).unwrap(), 4_500);
}

#[test]
fn streaks_longest_and_current() {
    let off = 180;
    let at = |d: i64| local(2026, 12, d, 20, 0, off);
    let (s, now) = store_at(local(2026, 12, 6, 22, 0, off));
    for d in [1, 2, 3, 5, 6] {
        rec(&s, e("a", "A", 3 * MIN, at(d)));
    }
    // A short, uncounted listen does not keep a streak alive.
    rec(&s, e("a", "A", 10_000, at(4)).reason(EndedReason::Skipped));
    let range = |n: i64| StatsRange::new(local(2026, 12, 1, 0, 0, off), n, off);

    let st = s
        .listening_stats(range(now.load(Ordering::SeqCst) * 1000))
        .unwrap();
    let l = st.longest_streak.clone().unwrap();
    assert_eq!(
        (l.days, l.start, l.end),
        (3, date(2026, 12, 1), date(2026, 12, 3))
    );
    assert_eq!(st.current_streak_days, 2);

    // Next day without a listen yet: the streak is still alive (until it ends).
    let t = local(2026, 12, 7, 12, 0, off);
    now.store(t / 1000, Ordering::SeqCst);
    assert_eq!(s.listening_stats(range(t)).unwrap().current_streak_days, 2);
    // Two days later it is broken.
    let t = local(2026, 12, 8, 12, 0, off);
    now.store(t / 1000, Ordering::SeqCst);
    assert_eq!(s.listening_stats(range(t)).unwrap().current_streak_days, 0);
}

#[test]
fn new_artists_are_first_counted_inside_the_range() {
    let (s, _) = store_at(NOW());
    let before = utc(2026, 11, 20, 10, 0);
    let inside = utc(2026, 12, 10, 10, 0);
    rec(&s, e("a", "Eski", 3 * MIN, before));
    // Only a short, uncounted listen before the range: still new later.
    rec(
        &s,
        e("b", "Yarım", 10_000, before).reason(EndedReason::Skipped),
    );
    rec(&s, e("a", "Eski", 3 * MIN, inside));
    rec(&s, e("b", "Yarım", 3 * MIN, inside));
    rec(&s, e("c", "Yeni", 5 * MIN, inside));
    // Name matching is case/diacritic-insensitive: "ESKİ" is the same artist.
    rec(&s, e("d", "ESKİ", 2 * MIN, inside));
    // Skipped quickly in range: not a discovery.
    rec(
        &s,
        e("x", "Atlandı", 10_000, inside).reason(EndedReason::Skipped),
    );

    let r = StatsRange::new(utc(2026, 12, 1, 0, 0), NOW(), 180);
    let st = s.listening_stats(r).unwrap();
    let new: Vec<&str> = st.new_artists.iter().map(|a| a.name.as_str()).collect();
    assert_eq!(new, ["Yeni", "Yarım"]);
    assert_eq!(st.new_artist_count, 2);
    assert_eq!(st.distinct_artists, 3);
    let top = &st.top_artists[0];
    assert_eq!((top.name.as_str(), top.minutes, top.plays), ("Eski", 5, 2));
}

#[test]
fn comparison_with_the_previous_equal_range() {
    let (s, _) = store_at(NOW());
    let r = StatsRange::new(utc(2026, 12, 5, 0, 0), utc(2026, 12, 12, 0, 0), 0);
    rec(&s, e("a", "A", 10 * MIN, utc(2026, 12, 1, 10, 0))); // previous week
    rec(&s, e("a", "A", 10 * MIN, utc(2026, 12, 6, 10, 0)));
    rec(&s, e("b", "A", 5 * MIN, utc(2026, 12, 7, 10, 0)));
    rec(&s, e("c", "A", 3 * MIN, utc(2026, 11, 20, 10, 0))); // older, ignored
    let c = s.listening_stats(r).unwrap().comparison.unwrap();
    assert_eq!(c.previous.start_ms, utc(2026, 11, 28, 0, 0));
    assert_eq!((c.previous_minutes, c.previous_plays), (10, 1));
    assert!((c.minutes_change_pct.unwrap() - 50.0).abs() < 1e-9);
    assert!((c.plays_change_pct.unwrap() - 100.0).abs() < 1e-9);
    // Nothing before: no percentage.
    let r0 = StatsRange::new(utc(2026, 11, 25, 0, 0), utc(2026, 11, 26, 0, 0), 0);
    assert_eq!(
        s.listening_stats(r0)
            .unwrap()
            .comparison
            .unwrap()
            .minutes_change_pct,
        None
    );
}

#[test]
fn top_lists_repeat_day_and_shares() {
    let (s, _) = store_at(NOW());
    let d1 = utc(2026, 12, 9, 10, 0);
    let d2 = utc(2026, 12, 10, 10, 0);
    for i in 0..4 {
        rec(&s, e("hit", "A", 3 * MIN, d1 + i * HOUR).album("x"));
    }
    rec(&s, e("hit", "A", 3 * MIN, d2).album("x"));
    rec(&s, e("b", "B", 10 * MIN, d2).album("y"));
    rec(&s, e("c", "B", MIN, d2));
    let st = s.listening_stats(StatsRange::all_time(NOW(), 0)).unwrap();
    assert_eq!(st.top_tracks[0].track_id, "hit");
    assert_eq!(st.top_tracks[0].plays, 5);
    assert_eq!(st.top_tracks[0].artists, ["A"]);
    // Artists rank by minutes: B 11, A 15.
    assert_eq!(st.top_artists[0].name, "A");
    assert!((st.top_artists[0].share_pct - 15.0 * 100.0 / 26.0).abs() < 1e-6);
    assert_eq!(st.top_albums[0].album_id, "x");
    assert_eq!(st.top_albums[0].name, "Albüm x");
    assert_eq!(st.distinct_albums, 2);
    let rd = st.most_repeated_in_a_day.unwrap();
    assert_eq!((rd.track_id.as_str(), rd.plays), ("hit", 4));
    assert_eq!(rd.date, date(2026, 12, 9));
    assert_eq!(st.peak_day.unwrap().date, date(2026, 12, 10));
}

#[test]
fn artist_credits_are_capped() {
    let (s, _) = store_at(NOW());
    let mut ev = e("a", "x", 3 * MIN, utc(2026, 12, 10, 10, 0)).build();
    ev.artists = (0..15)
        .map(|i| ListenArtist {
            id: Some(format!("id{i}")),
            name: format!("{}{i}", "n".repeat(300)),
        })
        .collect();
    s.record_listen(ev).unwrap();
    let st = s.listening_stats(StatsRange::all_time(NOW(), 0)).unwrap();
    assert_eq!(st.distinct_artists, 10);
    assert!(st.top_artists.iter().all(|a| a.name.chars().count() == 200));
}

/// Adds `minutes` of counted listening at local hour `hour` on 2026-06-`day` (a weekday
/// unless chosen otherwise).
fn listen_at(s: &Store, track: &str, artist: &str, day: i64, hour: i64, minutes: u64) {
    rec(
        s,
        e(
            track,
            artist,
            minutes * MIN,
            local(2026, 6, day, hour, 0, 180),
        ),
    );
}

fn year(s: &Store) -> flowy_store::YearSummary {
    s.year_summary(2026, 180).unwrap()
}

#[test]
fn year_summary_insufficient_data() {
    let (s, _) = store_at(NOW());
    listen_at(&s, "a", "A", 3, 12, 50);
    // Uncounted minutes do not help.
    rec(
        &s,
        e("b", "A", 25_000, local(2026, 6, 3, 13, 0, 180)).reason(EndedReason::Skipped),
    );
    let y = year(&s);
    assert!(y.insufficient_data);
    assert!(y.primary_label.is_none() && y.secondary_labels.is_empty());
    listen_at(&s, "a", "A", 4, 12, 10);
    assert!(!year(&s).insufficient_data);
}

/// Base listening spread over weekday daytime with many artists heard before 2026.
fn balanced(s: &Store) {
    for (i, name) in ["A", "B", "C", "D", "E", "F"].iter().enumerate() {
        rec(s, e("old", name, 3 * MIN, local(2025, 5, 1, 12, 0, 180)));
        // 1..=5 June 2026 are Monday..Friday.
        listen_at(
            s,
            &format!("t{i}"),
            name,
            (i % 5) as i64 + 1,
            12 + (i % 3) as i64,
            20,
        );
    }
}

#[test]
fn year_summary_balanced_falls_back_to_dengeli() {
    let (s, _) = store_at(NOW());
    balanced(&s);
    let y = year(&s);
    assert!(!y.insufficient_data);
    let p = y.primary_label.unwrap();
    assert_eq!(p.kind, PersonalityKind::Dengeli);
    assert!(y.secondary_labels.is_empty());
    assert_eq!(y.months.len(), 12);
    assert_eq!(y.months[5].minutes, 120);
    assert_eq!(y.months[0].top_artist, None);
    assert_eq!(y.days_listened, 5);
    let first = y.first_listen.unwrap();
    assert_eq!(first.date, date(2026, 6, 1));
}

#[test]
fn night_owl_threshold() {
    // 120 balanced minutes; night minutes n give share n / (120 + n).
    // 64 -> 34.8 % (no), 65 -> 35.1 % (yes).
    for (n, expect) in [(64u64, false), (65, true)] {
        let (s, _) = store_at(NOW());
        balanced(&s);
        listen_at(&s, "night", "A", 2, 23, n / 2);
        listen_at(&s, "night", "A", 3, 2, n - n / 2);
        let y = year(&s);
        let kinds: Vec<_> = std::iter::once(y.primary_label.clone().unwrap().kind)
            .chain(y.secondary_labels.iter().map(|l| l.kind))
            .collect();
        assert_eq!(
            kinds.contains(&PersonalityKind::GeceKusu),
            expect,
            "{n}: {kinds:?}"
        );
        if expect {
            let l = y
                .primary_label
                .iter()
                .chain(&y.secondary_labels)
                .find(|l| l.kind == PersonalityKind::GeceKusu)
                .unwrap();
            // 65 of 185 listened minutes at night: 35.1 % rounds to 35.
            assert_eq!(l.detail, PersonalityDetail::Percent(35));
        }
    }
}

#[test]
fn repeat_loyal_explorer_weekend_and_morning_labels() {
    // Tekrarcı: 50 counted plays of one track.
    let (s, _) = store_at(NOW());
    balanced(&s);
    for i in 0..50 {
        rec(
            &s,
            e(
                "loop",
                "A",
                MIN,
                local(2026, 6, 2, 13, 0, 180) + i * MIN as i64,
            ),
        );
    }
    let y = year(&s);
    let all: Vec<_> = y
        .primary_label
        .iter()
        .chain(&y.secondary_labels)
        .map(|l| l.kind)
        .collect();
    assert!(all.contains(&PersonalityKind::Tekrarci), "{all:?}");
    // A: 20 + 50 of 170 minutes (41 %) -> also Sadık Hayran.
    assert!(all.contains(&PersonalityKind::SadikHayran), "{all:?}");
    assert!(all.len() <= 3);

    // 49 plays is not enough.
    let (s, _) = store_at(NOW());
    balanced(&s);
    for i in 0..49 {
        rec(
            &s,
            e(
                "loop",
                "Z",
                MIN,
                local(2026, 6, 2, 13, 0, 180) + i * MIN as i64,
            ),
        );
    }
    let y = year(&s);
    assert!(
        y.primary_label
            .iter()
            .chain(&y.secondary_labels)
            .all(|l| l.kind != PersonalityKind::Tekrarci)
    );

    // Kâşif: every artist is new this year (>= 5 artists) and there is earlier history.
    // Each artist is exactly 20 % of the time: Sadık Hayran's bound is inclusive.
    let kasif = |prior: bool| {
        let (s, _) = store_at(NOW());
        if prior {
            rec(&s, e("old", "Eski", 3 * MIN, local(2025, 5, 1, 12, 0, 180)));
        }
        for (i, name) in ["K1", "K2", "K3", "K4", "K5"].iter().enumerate() {
            listen_at(
                &s,
                &format!("k{i}"),
                name,
                i as i64 + 1,
                12 + i as i64 % 3,
                15,
            );
        }
        let y = year(&s);
        let all: Vec<_> = y
            .primary_label
            .iter()
            .chain(&y.secondary_labels)
            .map(|l| l.kind)
            .collect();
        all
    };
    assert_eq!(
        kasif(true),
        [PersonalityKind::Kasif, PersonalityKind::SadikHayran]
    );
    // A first year without earlier history is not "exploring".
    assert_eq!(kasif(false), [PersonalityKind::SadikHayran]);

    // Weekend: 6-7 June 2026 are Saturday and Sunday; morning: 05:00-10:00.
    let (s, _) = store_at(NOW());
    balanced(&s);
    listen_at(&s, "we", "A", 6, 7, 50);
    listen_at(&s, "we", "B", 7, 8, 50);
    let y = year(&s);
    let all: Vec<_> = y
        .primary_label
        .iter()
        .chain(&y.secondary_labels)
        .map(|l| l.kind)
        .collect();
    assert!(
        all.contains(&PersonalityKind::HaftaSonuDinleyicisi),
        "{all:?}"
    );
    assert!(all.contains(&PersonalityKind::Sabahci), "{all:?}");
}

#[test]
fn year_summary_months_and_boundaries() {
    let (s, _) = store_at(NOW());
    // 2025-12-31 22:00 UTC is 2026-01-01 01:00 in UTC+3: it belongs to 2026.
    rec(&s, e("ny", "Yılbaşı", 40 * MIN, utc(2025, 12, 31, 22, 0)));
    rec(&s, e("m", "Mart", 30 * MIN, local(2026, 3, 10, 12, 0, 180)));
    rec(
        &s,
        e("m2", "Mart2", 10 * MIN, local(2026, 3, 11, 12, 0, 180)),
    );
    let y = year(&s);
    assert_eq!(y.months[0].top_artist.as_ref().unwrap().name, "Yılbaşı");
    assert_eq!(y.months[2].top_artist.as_ref().unwrap().name, "Mart");
    assert_eq!(y.months[2].plays, 2);
    let f = y.first_listen.unwrap();
    assert_eq!((f.track_id.as_str(), f.date), ("ny", date(2026, 1, 1)));
    assert_eq!(y.top_day.unwrap().date, date(2026, 1, 1));
    assert_eq!(y.days_listened, 3);
}

#[test]
fn retention_prunes_events_older_than_five_years() {
    let now = NOW();
    let six_years = 6 * 365 * DAY;
    // Recorded while it was recent; years pass.
    let (s, clock) = store_at(now - six_years + DAY);
    assert!(rec(&s, e("old", "A", 3 * MIN, now - six_years)));
    clock.store(now / 1000, Ordering::SeqCst);
    rec(&s, e("keep", "A", 3 * MIN, now - 4 * 365 * DAY));
    assert_eq!(
        s.listen_event_count().unwrap(),
        1,
        "old row pruned on insert"
    );
    // An event already older than the retention window is not stored.
    assert!(!rec(&s, e("old2", "A", 3 * MIN, now - six_years)));
    assert_eq!(s.listen_event_count().unwrap(), 1);
}

#[test]
fn clear_and_exports() {
    let (s, _) = store_at(NOW());
    let mut ev = e("=1+1", "+cmd", 3 * MIN, utc(2026, 12, 10, 10, 5))
        .off(-300)
        .album("@x")
        .build();
    ev.title = "-2, \"tırnak\"".into();
    ev.album_name = Some("=HYPERLINK(\"http://x\")".into());
    s.record_listen(ev).unwrap();

    let mut csv = Vec::new();
    assert_eq!(s.export_listen_events_csv(&mut csv).unwrap(), 1);
    let csv = String::from_utf8(csv).unwrap();
    let mut lines = csv.lines();
    assert!(
        lines
            .next()
            .unwrap()
            .starts_with("id,provider,track_id,title")
    );
    let row = lines.next().unwrap();
    assert!(row.contains(",'=1+1,"), "{row}");
    assert!(row.contains(",\"'-2, \"\"tırnak\"\"\","), "{row}");
    assert!(row.contains(",'+cmd,"), "{row}");
    assert!(row.contains(",'@x,"), "{row}");
    assert!(row.contains(",\"'=HYPERLINK(\"\"http://x\"\")\","), "{row}");
    // Numeric cells stay numeric (negative offset not prefixed).
    assert!(row.contains(",2026-12-10 05:05,-300,completed,1"), "{row}");

    let mut json = Vec::new();
    assert_eq!(s.export_listen_events_json(&mut json).unwrap(), 1);
    let v: serde_json::Value = serde_json::from_slice(&json).unwrap();
    assert_eq!(v[0]["track_id"], "=1+1");
    assert_eq!(v[0]["ended_reason"], "completed");
    assert_eq!(v[0]["utc_offset_min"], -300);

    s.clear_listen_events().unwrap();
    assert_eq!(s.listen_event_count().unwrap(), 0);
    let mut json = Vec::new();
    s.export_listen_events_json(&mut json).unwrap();
    let v: serde_json::Value = serde_json::from_slice(&json).unwrap();
    assert_eq!(v.as_array().unwrap().len(), 0);
}

#[test]
fn fifty_thousand_events_stay_fast() {
    let now = NOW();
    let (s, _) = store_at(now);
    let start = utc(2026, 1, 1, 0, 0);
    let span = now - start;
    let events: Vec<ListenEvent> = (0..50_000i64)
        .map(|i| {
            let mut ev = e(
                &format!("t{}", i % 3000),
                &format!("Sanatçı {}", i % 400),
                ((i % 7) as u64 + 1) * 40_000,
                start + (i * 7919 % 50_000) * (span / 50_000),
            );
            if i % 5 == 0 {
                ev.artists
                    .push((Some(format!("f{}", i % 50)), "Konuk".into()));
            }
            if i % 9 == 0 {
                ev.reason = EndedReason::Skipped;
                ev.listened = 8_000;
            }
            ev.album(&format!("al{}", i % 500)).build()
        })
        .collect();
    let t = Instant::now();
    let imported = s
        .import_listen_events(events, 180, |_| {}, &AtomicBool::new(false))
        .unwrap();
    eprintln!("50k import: {:?}", t.elapsed());
    assert_eq!(imported.inserted, 50_000);

    let t0 = Instant::now();
    let st = s.listening_stats(StatsRange::this_year(now, 180)).unwrap();
    let stats_time = t0.elapsed();
    assert_eq!(st.total_events, 50_000);
    assert_eq!(st.top_tracks.len(), 50);
    assert_eq!(st.top_albums.len(), 20);

    let t1 = Instant::now();
    let y = s.year_summary(2026, 180).unwrap();
    let year_time = t1.elapsed();
    assert!(!y.insufficient_data);
    assert!(y.primary_label.is_some());

    let t2 = Instant::now();
    s.listening_stats(StatsRange::all_time(now, 180)).unwrap();
    let all_time = t2.elapsed();
    eprintln!("50k events: stats {stats_time:?}, year {year_time:?}, all time {all_time:?}");
    // Lenient bound for unoptimized builds (release target: < 50 ms).
    for t in [stats_time, year_time, all_time] {
        assert!(t.as_secs_f64() < 2.0, "too slow: {t:?}");
    }
}
