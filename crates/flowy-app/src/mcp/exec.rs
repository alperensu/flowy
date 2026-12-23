//! Doğrulanmış araç çağrılarını Flowy'nin gerçek işlerine çevirir. Yan etkiler [`Host`]
//! arkasındadır (çekirdek komutları, bildirim, arayüz ayarları, ağ); testte sahte ana makine
//! kullanılır.

use std::collections::HashSet;
use std::future::Future;
use std::pin::Pin;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};

use flowy_core::{AppCommand, QueueSource, RepeatMode};
use flowy_mcp::settings::SettingValue;
use flowy_mcp::tools::{Call, SearchKind, StatsRange};
use flowy_plugin_api::{SearchResults, Track};
use flowy_store::{LibrarySort, StatsPreset, Store};
use serde_json::{Value, json};

use super::server::{CallFuture, Executor};
use super::state;

pub type HostFuture<T> = Pin<Box<dyn Future<Output = Result<T, String>> + Send>>;

/// Flowy'nin dış dünyasına açılan her şey (tek yerde, test edilebilir).
pub trait Host: Send + Sync {
    /// Çekirdeğe komut gönderir (birlikte dinleme konuk kilidi dahil, arayüzle aynı kurallar).
    /// Gönderilemezse ajana gösterilecek hata.
    fn send(&self, cmd: AppCommand) -> Result<(), String>;
    /// Ajanın değiştirici bir işlemi için kısa bildirim ("Yapay zekâ ajanı: …").
    fn announce(&self, call: &Call);
    /// Çalma listeleri/kitaplık değişti: kenar çubuğu ve sayfa yeniden okunur.
    fn library_changed(&self);
    /// Ses düzeyi (0..1): çubuk, çekirdek ve kalıcı ayar Flowy'nin kendi yolundan. Arayüz
    /// uygulayana kadar beklenir.
    fn set_volume(&self, volume: f32) -> HostFuture<()>;
    /// Ayarlar sayfasının kendi işleyicisinden geçirerek uygular.
    fn apply_setting(&self, key: &'static str, value: SettingValue) -> HostFuture<()>;
    fn fetch_track(&self, video_id: String) -> HostFuture<Track>;
    fn search(&self, query: String) -> HostFuture<SearchResults>;
}

pub struct Exec {
    host: Arc<dyn Host>,
    store: Store,
    /// Sunucu kapatılırken `false` olur; açık bağlantılardan gelen çağrılar da reddedilir.
    enabled: Arc<AtomicBool>,
}

impl Exec {
    pub fn new(host: Arc<dyn Host>, store: Store) -> Exec {
        Exec::with_switch(host, store, Arc::new(AtomicBool::new(true)))
    }

    pub fn with_switch(host: Arc<dyn Host>, store: Store, enabled: Arc<AtomicBool>) -> Exec {
        Exec {
            host,
            store,
            enabled,
        }
    }
}

/// Dış kaynaklı metin taşıyan sonuçlara uyarı ekler (başlıklar komut değildir).
fn with_notice(mut v: Value) -> Value {
    if let Some(o) = v.as_object_mut() {
        o.insert("notice".into(), json!(flowy_mcp::tools::UNTRUSTED_NOTICE));
    }
    v
}

impl Executor for Exec {
    fn run(&self, call: Call) -> CallFuture {
        let (host, store) = (self.host.clone(), self.store.clone());
        let enabled = self.enabled.clone();
        Box::pin(async move {
            if !enabled.load(Ordering::Acquire) {
                return Err("Flowy's AI connection is turned off".into());
            }
            let external = call.returns_external_text();
            let result = Self::dispatch(host, store, call).await;
            result.map(|v| if external { with_notice(v) } else { v })
        })
    }
}

impl Exec {
    async fn dispatch(host: Arc<dyn Host>, store: Store, call: Call) -> Result<Value, String> {
        if call.is_mutating() {
            // Yalnız eylem adı yazılır, argümanlar yazılmaz.
            crate::diag::log("mcp", call.action_name());
            host.announce(&call);
        }
        run_call(host.as_ref(), &store, call).await
    }
}

fn artists_line(t: &Track) -> Vec<&str> {
    t.artists.iter().map(|a| a.name.as_str()).collect()
}

/// Ajana giden şarkı özeti. Yerel dosyalar için yalnız kimlik (UUID), başlık, sanatçı ve albüm
/// gider; dosya yolu, klasör ve kapak anahtarı hiçbir zaman eklenmez.
pub fn track_json(t: &Track) -> Value {
    let mut v = json!({
        "video_id": t.id,
        "title": t.title,
        "artists": artists_line(t),
        "album": t.album.as_ref().map(|a| a.name.as_str()),
        "duration_seconds": t.duration_ms.map(|m| m / 1000),
        "explicit": t.explicit,
    });
    if flowy_core::is_local(t) {
        v["local_file"] = json!(true);
    }
    v
}

fn state_name(s: flowy_audio::PlaybackState) -> &'static str {
    match s {
        flowy_audio::PlaybackState::Playing => "playing",
        flowy_audio::PlaybackState::Paused => "paused",
        flowy_audio::PlaybackState::Stopped => "stopped",
    }
}

fn store_err(e: anyhow::Error) -> String {
    crate::warn(format!("MCP: depo hatası: {e:#}"));
    "Flowy could not read or write its library".to_string()
}

fn send(host: &dyn Host, cmd: AppCommand) -> Result<(), String> {
    host.send(cmd)
}

fn playlist_exists(store: &Store, id: i64) -> Result<(), String> {
    if store
        .playlists()
        .map_err(store_err)?
        .iter()
        .any(|p| p.id == id)
    {
        Ok(())
    } else {
        Err(format!("playlist {id} does not exist (see list_playlists)"))
    }
}

/// Şarkıyı önce hatırlananlardan, yoksa sağlayıcıdan getirir.
async fn resolve(host: &dyn Host, id: &str) -> Result<Track, String> {
    if let Some(t) = state::lookup(id) {
        return Ok(t);
    }
    let t = host.fetch_track(id.to_string()).await?;
    state::remember(&t);
    Ok(t)
}

fn stats_preset(r: StatsRange) -> StatsPreset {
    match r {
        StatsRange::ThisWeek => StatsPreset::ThisWeek,
        StatsRange::ThisMonth => StatsPreset::ThisMonth,
        StatsRange::ThisYear => StatsPreset::ThisYear,
        StatsRange::Last7Days => StatsPreset::Last7Days,
        StatsRange::Last30Days => StatsPreset::Last30Days,
        StatsRange::AllTime => StatsPreset::AllTime,
    }
}

/// Same order as the search page. Songs from the likes and playlists join too (they are the
/// answer when the network fails): the other tools can read those anyway. The history,
/// downloads and the paired computer only order what the provider sent. Every song has a
/// YouTube id, the other tools take nothing else.
async fn personal_search(
    store: &Store,
    query: &str,
    found: Result<SearchResults, String>,
    songs: bool,
) -> Result<SearchResults, String> {
    use flowy_core::Join;
    let usable = |t: &Track| t.provider == flowy_ytmusic::PROVIDER_ID;
    let query = query.to_string();
    let (tx, rx) = tokio::sync::oneshot::channel();
    flowy_core::on_search_thread(store, move |store| {
        let now = flowy_store::unix_now_ms();
        let result = match found {
            Ok(mut r) => {
                flowy_core::personalize_with_store(store, &mut r, &query, now, Join::Shareable);
                r.tracks.retain(usable);
                Ok(r)
            }
            Err(e) => {
                let mut own = flowy_core::own_results(store, &query, now, Join::Shareable);
                own.tracks.retain(usable);
                if !songs || own.tracks.is_empty() {
                    Err(e)
                } else {
                    Ok(own)
                }
            }
        };
        let _ = tx.send(result);
    });
    rx.await.map_err(|_| "search failed".to_string())?
}

pub async fn run_call(host: &dyn Host, store: &Store, call: Call) -> Result<Value, String> {
    match call {
        Call::Search { query, kind, limit } => {
            let found = host.search(query.clone()).await;
            let r = personal_search(store, &query, found, kind == SearchKind::Songs).await?;
            for t in &r.tracks {
                state::remember(t);
            }
            Ok(match kind {
                SearchKind::Songs => {
                    json!({ "songs": r.tracks.iter().take(limit).map(track_json).collect::<Vec<_>>() })
                }
                SearchKind::Albums => json!({ "albums": r.albums.iter().take(limit).map(|a| json!({
                    "id": a.id, "title": a.title,
                    "artists": a.artists.iter().map(|x| x.name.as_str()).collect::<Vec<_>>(),
                    "year": a.year,
                })).collect::<Vec<_>>() }),
                SearchKind::Artists => {
                    json!({ "artists": r.artists.iter().take(limit).map(|a| json!({
                    "id": a.id, "name": a.name,
                })).collect::<Vec<_>>() })
                }
                SearchKind::Playlists => {
                    json!({ "playlists": r.playlists.iter().take(limit).map(|p| json!({
                    "id": p.id, "title": p.title, "owner": p.owner, "track_count": p.track_count,
                })).collect::<Vec<_>>() })
                }
            })
        }
        Call::NowPlaying => {
            let s = state::snapshot();
            let Some(np) = s.now else {
                return Ok(json!({ "state": "stopped", "track": null }));
            };
            Ok(json!({
                "state": state_name(np.state),
                "track": np.track.as_ref().map(track_json),
                "position_seconds": s.position_ms / 1000,
                "duration_seconds": s.duration_ms.map(|m| m / 1000),
                "volume": (np.volume * 100.0).round() as u32,
                "repeat": match np.repeat { RepeatMode::Off => "off", RepeatMode::All => "all", RepeatMode::One => "one" },
                "shuffle": np.shuffle,
                "liked": np.liked,
                "queue_source": np.source.as_ref().map(crate::pages::settings::source_to_string),
            }))
        }
        Call::GetQueue { limit } => {
            let s = state::snapshot();
            Ok(json!({
                "upcoming": s.queue.iter().take(limit).map(track_json).collect::<Vec<_>>(),
                "total_upcoming": s.queue.len(),
            }))
        }
        Call::ListPlaylists { limit } => {
            let lists = store
                .playlists_sorted(LibrarySort::Recent)
                .map_err(store_err)?;
            Ok(json!({
                "playlists": lists.iter().take(limit).map(|p| json!({
                    "id": p.id, "name": p.name, "track_count": p.track_count,
                })).collect::<Vec<_>>(),
                "liked_songs": store.liked_count().map_err(store_err)?,
            }))
        }
        Call::GetPlaylist { id, limit } => {
            playlist_exists(store, id)?;
            let tracks = store.playlist_tracks(id).map_err(store_err)?;
            for t in tracks.iter().take(limit) {
                state::remember(t);
            }
            Ok(json!({
                "id": id,
                "total": tracks.len(),
                "tracks": tracks.iter().take(limit).map(track_json).collect::<Vec<_>>(),
            }))
        }
        Call::ListLiked { limit } => {
            let liked = store.liked().map_err(store_err)?;
            for t in liked.iter().take(limit) {
                state::remember(t);
            }
            Ok(json!({
                "total": liked.len(),
                "tracks": liked.iter().take(limit).map(track_json).collect::<Vec<_>>(),
            }))
        }
        Call::GetStats { range } => {
            let range = flowy_store::StatsRange::preset(
                stats_preset(range),
                flowy_store::unix_now_ms(),
                flowy_store::local_utc_offset_min(),
            );
            let s = store.listening_stats(range).map_err(store_err)?;
            Ok(json!({
                "minutes_listened": s.total_minutes,
                "counted_plays": s.counted_plays,
                "skipped": s.skipped,
                "distinct_tracks": s.distinct_tracks,
                "distinct_artists": s.distinct_artists,
                "current_streak_days": s.current_streak_days,
                "top_tracks": s.top_tracks.iter().take(10).map(|t| json!({
                    "title": t.title, "artists": t.artists, "plays": t.plays, "minutes": t.minutes,
                })).collect::<Vec<_>>(),
                "top_artists": s.top_artists.iter().take(10).map(|a| json!({
                    "name": a.name, "plays": a.plays, "minutes": a.minutes,
                })).collect::<Vec<_>>(),
                "top_albums": s.top_albums.iter().take(10).map(|a| json!({
                    "name": a.name, "artists": a.artists, "plays": a.plays,
                })).collect::<Vec<_>>(),
            }))
        }
        Call::GetSettings => Ok(super::settings_view::read(store, &state::snapshot())),

        Call::Play => {
            let np = state::snapshot().now.filter(|n| n.track.is_some());
            match np.map(|n| n.state) {
                None => Err("nothing is loaded; use play_track or play_playlist first".into()),
                Some(flowy_audio::PlaybackState::Playing) => Ok(json!({ "state": "playing" })),
                Some(_) => {
                    send(host, AppCommand::Play)?;
                    Ok(json!({ "state": "playing" }))
                }
            }
        }
        Call::Pause => {
            let np = state::snapshot().now.filter(|n| n.track.is_some());
            match np.map(|n| n.state) {
                Some(flowy_audio::PlaybackState::Playing) => {
                    send(host, AppCommand::Pause)?;
                    Ok(json!({ "state": "paused" }))
                }
                Some(_) => Ok(json!({ "state": "paused" })),
                None => Err("nothing is playing".into()),
            }
        }
        Call::Next => send(host, AppCommand::Next).map(|()| json!({ "done": true })),
        Call::Previous => send(host, AppCommand::Prev).map(|()| json!({ "done": true })),
        Call::Seek { seconds } => {
            let s = state::snapshot();
            if s.now.as_ref().and_then(|n| n.track.as_ref()).is_none() {
                return Err("nothing is loaded".into());
            }
            let ms = seconds.saturating_mul(1000);
            if s.duration_ms.is_some_and(|d| ms > d) {
                return Err("position is beyond the end of the track".into());
            }
            send(host, AppCommand::Seek(ms))?;
            Ok(json!({ "position_seconds": seconds }))
        }
        Call::SetVolume { percent } => {
            // Tek çağrıda büyük sıçrama (ani yüksek ses) sınırlanır; ajan kademeli ilerler.
            let current = state::snapshot()
                .now
                .map(|n| (n.volume * 100.0).round().clamp(0.0, 100.0) as u8);
            let step = flowy_mcp::limits::MAX_VOLUME_STEP;
            let applied = match current {
                Some(c) if percent > c.saturating_add(step) => c.saturating_add(step),
                Some(c) if percent < c.saturating_sub(step) => c.saturating_sub(step),
                _ => percent,
            };
            host.set_volume(f32::from(applied.min(100)) / 100.0).await?;
            if applied == percent {
                Ok(json!({ "volume": applied }))
            } else {
                Ok(json!({
                    "volume": applied,
                    "requested": percent,
                    "note": format!("The volume changes by at most {step} points per call; call set_volume again to continue."),
                }))
            }
        }
        Call::PlayTrack { video_id } => {
            let t = resolve(host, &video_id).await?;
            send(host, AppCommand::PlayTrack(t.clone()))?;
            Ok(json!({ "playing": track_json(&t) }))
        }
        Call::PlayPlaylist { id } => {
            playlist_exists(store, id)?;
            let tracks = store.playlist_tracks(id).map_err(store_err)?;
            if tracks.is_empty() {
                return Err("the playlist is empty".into());
            }
            let n = tracks.len();
            send(
                host,
                AppCommand::PlayContext {
                    tracks,
                    start: 0,
                    source: QueueSource::Playlist(format!("local:{id}")),
                },
            )?;
            Ok(json!({ "playing_playlist": id, "tracks": n }))
        }
        Call::AddToQueue { video_id, next } => {
            let t = resolve(host, &video_id).await?;
            send(
                host,
                if next {
                    AppCommand::AddNext(t.clone())
                } else {
                    AppCommand::AddLast(t.clone())
                },
            )?;
            Ok(json!({ "queued": track_json(&t), "next": next }))
        }

        Call::CreatePlaylist { name } => {
            let id = store.create_playlist(&name, None).map_err(store_err)?;
            host.library_changed();
            Ok(json!({ "id": id, "name": name }))
        }
        Call::RenamePlaylist { id, name } => {
            playlist_exists(store, id)?;
            store.rename_playlist(id, &name).map_err(store_err)?;
            let _ = host.send(AppCommand::LocalPlaylistChanged);
            host.library_changed();
            Ok(json!({ "id": id, "name": name }))
        }
        Call::AddToPlaylist { id, video_ids } => {
            playlist_exists(store, id)?;
            let present: HashSet<String> = store
                .playlist_tracks(id)
                .map_err(store_err)?
                .into_iter()
                .map(|t| t.id)
                .collect();
            let mut add = Vec::new();
            let mut missing = Vec::new();
            let mut skipped = 0usize;
            // En çok 8 ağ isteği aynı anda.
            for chunk in video_ids.chunks(8) {
                let mut set = tokio::task::JoinSet::new();
                for (i, vid) in chunk.iter().enumerate() {
                    if present.contains(vid) {
                        skipped += 1;
                        continue;
                    }
                    let vid = vid.clone();
                    if let Some(t) = state::lookup(&vid) {
                        set.spawn(async move { (i, vid, Ok(t)) });
                    } else {
                        let fut = host.fetch_track(vid.clone());
                        set.spawn(async move { (i, vid, fut.await) });
                    }
                }
                let mut got = Vec::new();
                while let Some(r) = set.join_next().await {
                    if let Ok(r) = r {
                        got.push(r);
                    }
                }
                got.sort_by_key(|(i, _, _)| *i);
                for (_, vid, r) in got {
                    match r {
                        Ok(t) => {
                            state::remember(&t);
                            add.push(t);
                        }
                        Err(_) => missing.push(vid),
                    }
                }
            }
            if !add.is_empty() {
                store.add_to_playlist(id, &add).map_err(store_err)?;
                let _ = host.send(AppCommand::LocalPlaylistChanged);
                host.library_changed();
            }
            Ok(json!({ "added": add.len(), "already_in_playlist": skipped, "not_found": missing }))
        }
        Call::RemoveFromPlaylist { id, video_ids } => {
            playlist_exists(store, id)?;
            let wanted: HashSet<&str> = video_ids.iter().map(String::as_str).collect();
            // Rows by entry id: a phone move between the read and the removal makes the
            // removal fail instead of taking out other tracks.
            let rows: Vec<flowy_store::EntryRef> = store
                .playlist_entries(id)
                .map_err(store_err)?
                .iter()
                .filter(|e| wanted.contains(e.track.id.as_str()))
                .filter_map(|e| e.entry_ref())
                .collect();
            if rows.is_empty() {
                return Ok(json!({ "removed": 0 }));
            }
            let removed = store
                .remove_playlist_rows(id, &rows)
                .map_err(store_err)?
                .value
                .len();
            let _ = host.send(AppCommand::LocalPlaylistChanged);
            host.library_changed();
            Ok(json!({ "removed": removed }))
        }
        Call::Like { video_id } => {
            let t = resolve(host, &video_id).await?;
            if store.is_liked(&t.provider, &t.id).map_err(store_err)? {
                return Ok(json!({ "liked": true, "changed": false }));
            }
            send(host, AppCommand::ToggleLike(t))?;
            Ok(json!({ "liked": true, "changed": true }))
        }
        Call::Unlike { video_id } => {
            let liked = store.liked().map_err(store_err)?;
            let Some(t) = liked.into_iter().find(|t| t.id == video_id) else {
                return Ok(json!({ "liked": false, "changed": false }));
            };
            send(host, AppCommand::ToggleLike(t))?;
            Ok(json!({ "liked": false, "changed": true }))
        }
        Call::SetSetting {
            key: "eq_preset",
            value,
        } => {
            // Çekirdek komutudur (Ayarlar sayfası da ekolayzeri çekirdeğe böyle iletir).
            let SettingValue::Str(id) = &value else {
                return Err("eq_preset must be a string".into());
            };
            if !flowy_core::EQ_PRESETS.iter().any(|p| p.id == id) {
                let ids: Vec<&str> = flowy_core::EQ_PRESETS.iter().map(|p| p.id).collect();
                return Err(format!(
                    "unknown equalizer preset '{id}'; available: {}",
                    ids.join(", ")
                ));
            }
            send(host, AppCommand::SetEqPreset(id.clone()))?;
            Ok(json!({ "key": "eq_preset", "value": value.to_json() }))
        }
        Call::SetSetting { key, value } => {
            host.apply_setting(key, value.clone()).await?;
            Ok(json!({ "key": key, "value": value.to_json() }))
        }
    }
}

// Testler genel çalma durumunu paylaşır; kilit bilerek `await` boyunca tutulur.
#[cfg(test)]
#[allow(clippy::await_holding_lock)]
mod tests {
    use super::*;
    use flowy_audio::PlaybackState;
    use flowy_core::{CoreEvent, NowPlaying};
    use flowy_plugin_api::ArtistRef;
    use std::sync::Mutex;

    fn track(id: &str) -> Track {
        Track {
            provider: "ytmusic".into(),
            id: id.into(),
            title: format!("Şarkı {id}"),
            artists: vec![ArtistRef {
                id: None,
                name: "Sanatçı".into(),
            }],
            album: None,
            duration_ms: Some(180_000),
            thumbnails: vec![],
            explicit: false,
            view_count: None,
        }
    }

    #[test]
    fn local_tracks_are_described_without_any_file_path() {
        let mut t = track("0b0c9c3e-6f64-4f2c-9d62-2d1d2f9c7a11");
        t.provider = flowy_core::LOCAL_PROVIDER.into();
        t.thumbnails = vec![flowy_plugin_api::Thumbnail {
            url: "local-cover:0123456789abcdef0123456789abcdef".into(),
            width: 512,
            height: 512,
        }];
        let json = track_json(&t).to_string();
        assert!(json.contains("\"local_file\":true"));
        assert!(
            !json.contains("local-cover"),
            "kapak anahtarı sızmaz: {json}"
        );
        for needle in [":\\\\", "\\\\", ".mp3", ".flac", "Users"] {
            assert!(!json.contains(needle), "{needle}: {json}");
        }
        assert!(
            track_json(&track("dQw4w9WgXcQ"))
                .get("local_file")
                .is_none()
        );
    }

    #[derive(Default)]
    struct Fake {
        sent: Mutex<Vec<AppCommand>>,
        announced: Mutex<Vec<&'static str>>,
        volume: Mutex<Option<f32>>,
        settings: Mutex<Vec<(&'static str, SettingValue)>>,
        library_changes: Mutex<u32>,
        blocked: Mutex<bool>,
    }

    impl Host for Fake {
        fn send(&self, cmd: AppCommand) -> Result<(), String> {
            if *self.blocked.lock().unwrap() {
                return Err("blocked by listen together".into());
            }
            self.sent.lock().unwrap().push(cmd);
            Ok(())
        }
        fn announce(&self, call: &Call) {
            self.announced.lock().unwrap().push(call.action_name());
        }
        fn library_changed(&self) {
            *self.library_changes.lock().unwrap() += 1;
        }
        fn set_volume(&self, v: f32) -> HostFuture<()> {
            *self.volume.lock().unwrap() = Some(v);
            Box::pin(async { Ok(()) })
        }
        fn apply_setting(&self, key: &'static str, value: SettingValue) -> HostFuture<()> {
            self.settings.lock().unwrap().push((key, value));
            Box::pin(async { Ok(()) })
        }
        fn fetch_track(&self, id: String) -> HostFuture<Track> {
            Box::pin(async move {
                if id.starts_with("bad") {
                    Err("not found".to_string())
                } else {
                    Ok(track(&id))
                }
            })
        }
        fn search(&self, _q: String) -> HostFuture<SearchResults> {
            Box::pin(async {
                Ok(SearchResults {
                    tracks: vec![track("aaaaaaaaaaa"), track("bbbbbbbbbbb")],
                    albums: vec![],
                    artists: vec![],
                    playlists: vec![],
                })
            })
        }
    }

    fn playing(state: PlaybackState) {
        state::observe(&CoreEvent::NowPlaying(NowPlaying {
            track: Some(track("aaaaaaaaaaa")),
            state,
            repeat: RepeatMode::Off,
            shuffle: false,
            volume: 0.5,
            liked: false,
            private_session: false,
            source: None,
            recommended: false,
            smart: false,
            smart_status: flowy_core::SmartStatus::default(),
        }));
        state::observe(&CoreEvent::Position {
            ms: 10_000,
            duration_ms: Some(180_000),
        });
    }

    async fn run(host: &Fake, store: &Store, call: Call) -> Result<Value, String> {
        run_call(host, store, call).await
    }

    fn parse(tool: &str, args: Value) -> Call {
        flowy_mcp::tools::parse_call(tool, &args).unwrap()
    }

    #[tokio::test]
    async fn playback_commands_map_and_are_idempotent() {
        let _g = state::TEST_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        state::reset_for_tests();
        let (h, st) = (Fake::default(), Store::open_in_memory().unwrap());
        assert!(run(&h, &st, Call::Pause).await.is_err());
        playing(PlaybackState::Playing);
        run(&h, &st, Call::Play).await.unwrap();
        assert!(h.sent.lock().unwrap().is_empty());
        run(&h, &st, Call::Pause).await.unwrap();
        assert!(matches!(h.sent.lock().unwrap()[0], AppCommand::Pause));
        playing(PlaybackState::Paused);
        h.sent.lock().unwrap().clear();
        run(&h, &st, Call::Pause).await.unwrap();
        assert!(h.sent.lock().unwrap().is_empty());
        run(&h, &st, Call::Play).await.unwrap();
        assert!(matches!(h.sent.lock().unwrap()[0], AppCommand::Play));
        run(&h, &st, Call::Next).await.unwrap();
        run(&h, &st, Call::Previous).await.unwrap();
        run(&h, &st, Call::Seek { seconds: 30 }).await.unwrap();
        assert!(run(&h, &st, Call::Seek { seconds: 9999 }).await.is_err());
        let sent = h.sent.lock().unwrap().clone();
        assert!(matches!(sent[1], AppCommand::Next));
        assert!(matches!(sent[2], AppCommand::Prev));
        assert!(matches!(sent[3], AppCommand::Seek(30_000)));
        run(&h, &st, Call::SetVolume { percent: 40 }).await.unwrap();
        assert_eq!(*h.volume.lock().unwrap(), Some(0.4));
        // Sıçrama sınırı: 50'den 100'e tek çağrıda çıkılamaz.
        let r = run(&h, &st, Call::SetVolume { percent: 100 })
            .await
            .unwrap();
        assert_eq!(
            (r["volume"].as_u64(), r["requested"].as_u64()),
            (Some(90), Some(100))
        );
        assert_eq!(*h.volume.lock().unwrap(), Some(0.9));
        let np = run(&h, &st, Call::NowPlaying).await.unwrap();
        assert_eq!(np["state"], "paused");
        assert_eq!(np["volume"], 50);
        state::reset_for_tests();
    }

    #[tokio::test]
    async fn track_commands_resolve_ids_and_map_to_core_commands() {
        let _g = state::TEST_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        state::reset_for_tests();
        let (h, st) = (Fake::default(), Store::open_in_memory().unwrap());
        run(
            &h,
            &st,
            parse("play_track", json!({"video_id": "ccccccccccc"})),
        )
        .await
        .unwrap();
        run(
            &h,
            &st,
            parse(
                "add_to_queue",
                json!({"video_id": "ddddddddddd", "next": true}),
            ),
        )
        .await
        .unwrap();
        run(
            &h,
            &st,
            parse("add_to_queue", json!({"video_id": "eeeeeeeeeee"})),
        )
        .await
        .unwrap();
        let sent = h.sent.lock().unwrap().clone();
        assert!(matches!(&sent[0], AppCommand::PlayTrack(t) if t.id == "ccccccccccc"));
        assert!(matches!(&sent[1], AppCommand::AddNext(t) if t.id == "ddddddddddd"));
        assert!(matches!(&sent[2], AppCommand::AddLast(t) if t.id == "eeeeeeeeeee"));
        assert!(
            run(
                &h,
                &st,
                parse("play_track", json!({"video_id": "badbadbadba"}))
            )
            .await
            .is_err()
        );
        // Arama sonuçları hatırlanır: sağlayıcıya gitmeden çalınabilir.
        let r = run(&h, &st, parse("search", json!({"query": "x"})))
            .await
            .unwrap();
        assert_eq!(r["songs"].as_array().unwrap().len(), 2);
        assert!(state::lookup("bbbbbbbbbbb").is_some());
        state::reset_for_tests();
    }

    #[tokio::test]
    async fn search_uses_the_personal_order_and_only_youtube_ids() {
        let st = Store::open_in_memory().unwrap();
        let named = |id: &str, provider: &str| {
            let mut t = track(id);
            t.provider = provider.into();
            t.title = "Lodos".into();
            t.artists[0].name = format!("Sanatçı {id}");
            t
        };
        st.like(&named("ccccccccccc", "ytmusic")).unwrap();
        st.like(&named("ddddddddddd", "local")).unwrap();
        // Dinleme geçmişi başka programlara açılmaz.
        st.record_play(
            &named("eeeeeeeeeee", "ytmusic"),
            flowy_store::unix_now_ms() / 1000,
        )
        .unwrap();
        let found = || SearchResults {
            tracks: vec![
                named("aaaaaaaaaaa", "ytmusic"),
                named("bbbbbbbbbbb", "ytmusic"),
            ],
            albums: vec![],
            artists: vec![],
            playlists: vec![],
        };
        let ids = |r: SearchResults| r.tracks.into_iter().map(|t| t.id).collect::<Vec<_>>();
        let r = personal_search(&st, "lodos", Ok(found()), true).await;
        assert_eq!(
            ids(r.unwrap()),
            ["ccccccccccc", "aaaaaaaaaaa", "bbbbbbbbbbb"]
        );
        // Ağ yoksa kendi şarkıları; hiç yoksa ya da sanatçı aranıyorsa hata bildirilir.
        let down = || Err("yok".to_string());
        let r = personal_search(&st, "lodos", down(), true).await;
        assert_eq!(ids(r.unwrap()), ["ccccccccccc"]);
        assert!(personal_search(&st, "poyraz", down(), true).await.is_err());
        assert!(personal_search(&st, "lodos", down(), false).await.is_err());
    }

    #[tokio::test]
    async fn likes_only_toggle_when_the_state_differs() {
        let _g = state::TEST_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        state::reset_for_tests();
        let (h, st) = (Fake::default(), Store::open_in_memory().unwrap());
        let like = || parse("like", json!({"video_id": "fffffffffff"}));
        let unlike = || parse("unlike", json!({"video_id": "fffffffffff"}));
        assert_eq!(run(&h, &st, unlike()).await.unwrap()["changed"], false);
        assert_eq!(run(&h, &st, like()).await.unwrap()["changed"], true);
        assert!(matches!(
            h.sent.lock().unwrap()[0],
            AppCommand::ToggleLike(_)
        ));
        st.like(&track("fffffffffff")).unwrap();
        h.sent.lock().unwrap().clear();
        assert_eq!(run(&h, &st, like()).await.unwrap()["changed"], false);
        assert_eq!(run(&h, &st, unlike()).await.unwrap()["changed"], true);
        assert_eq!(h.sent.lock().unwrap().len(), 1);
        state::reset_for_tests();
    }

    #[tokio::test]
    async fn playlist_tools_write_the_store_and_never_delete() {
        let _g = state::TEST_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        state::reset_for_tests();
        let (h, st) = (Fake::default(), Store::open_in_memory().unwrap());
        let r = run(
            &h,
            &st,
            parse("create_playlist", json!({"name": "  Yol  "})),
        )
        .await
        .unwrap();
        let id = r["id"].as_i64().unwrap();
        assert_eq!(st.playlists().unwrap()[0].name, "Yol");
        run(
            &h,
            &st,
            parse("rename_playlist", json!({"id": id, "name": "Yeni"})),
        )
        .await
        .unwrap();
        assert_eq!(st.playlists().unwrap()[0].name, "Yeni");
        let r = run(
            &h,
            &st,
            parse(
                "add_to_playlist",
                json!({"id": id, "video_ids": ["aaaaaaaaaaa", "bbbbbbbbbbb", "badbadbadba"]}),
            ),
        )
        .await
        .unwrap();
        assert_eq!(
            (
                r["added"].as_u64(),
                r["not_found"].as_array().unwrap().len()
            ),
            (Some(2), 1)
        );
        let r = run(
            &h,
            &st,
            parse(
                "add_to_playlist",
                json!({"id": id, "video_ids": ["aaaaaaaaaaa"]}),
            ),
        )
        .await
        .unwrap();
        assert_eq!(
            (r["added"].as_u64(), r["already_in_playlist"].as_u64()),
            (Some(0), Some(1))
        );
        let got = run(&h, &st, parse("get_playlist", json!({"id": id})))
            .await
            .unwrap();
        assert_eq!(got["total"], 2);
        let r = run(
            &h,
            &st,
            parse(
                "remove_from_playlist",
                json!({"id": id, "video_ids": ["aaaaaaaaaaa"]}),
            ),
        )
        .await
        .unwrap();
        assert_eq!(r["removed"], 1);
        assert_eq!(st.playlist_tracks(id).unwrap().len(), 1);
        // Liste hâlâ var; olmayan liste hata verir.
        assert_eq!(st.playlists().unwrap().len(), 1);
        assert!(
            run(&h, &st, parse("get_playlist", json!({"id": 999})))
                .await
                .is_err()
        );
        assert!(
            run(&h, &st, parse("play_playlist", json!({"id": id})))
                .await
                .is_ok()
        );
        assert!(matches!(
            &h.sent.lock().unwrap().last(),
            Some(AppCommand::PlayContext { start: 0, .. })
        ));
        assert!(*h.library_changes.lock().unwrap() >= 4);
        let l = run(&h, &st, parse("list_playlists", json!({})))
            .await
            .unwrap();
        assert_eq!(l["playlists"][0]["track_count"], 1);
        state::reset_for_tests();
    }

    #[tokio::test]
    async fn settings_go_to_the_host_and_eq_to_the_core() {
        let (h, st) = (Fake::default(), Store::open_in_memory().unwrap());
        run(
            &h,
            &st,
            parse("set_setting", json!({"key": "compact", "value": true})),
        )
        .await
        .unwrap();
        assert_eq!(
            h.settings.lock().unwrap()[0],
            ("compact", SettingValue::Bool(true))
        );
        let id = flowy_core::EQ_PRESETS[1].id;
        run(
            &h,
            &st,
            parse("set_setting", json!({"key": "eq_preset", "value": id})),
        )
        .await
        .unwrap();
        assert!(matches!(&h.sent.lock().unwrap()[0], AppCommand::SetEqPreset(p) if p == id));
        assert!(
            run(
                &h,
                &st,
                parse("set_setting", json!({"key": "eq_preset", "value": "nope"}))
            )
            .await
            .is_err()
        );
        assert!(
            run(
                &h,
                &st,
                parse("set_setting", json!({"key": "eq_preset", "value": "ozel"}))
            )
            .await
            .is_err()
        );
        assert_eq!(h.settings.lock().unwrap().len(), 1);
    }

    #[tokio::test]
    async fn guest_lock_errors_reach_the_agent_and_nothing_is_sent() {
        let _g = state::TEST_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        state::reset_for_tests();
        let (h, st) = (Fake::default(), Store::open_in_memory().unwrap());
        playing(PlaybackState::Playing);
        *h.blocked.lock().unwrap() = true;
        for call in [
            Call::Pause,
            Call::Next,
            Call::Previous,
            Call::Seek { seconds: 5 },
            parse("play_track", json!({"video_id": "ccccccccccc"})),
            parse("add_to_queue", json!({"video_id": "ddddddddddd"})),
        ] {
            let e = run(&h, &st, call).await.unwrap_err();
            assert!(e.contains("listen together"), "{e}");
        }
        assert!(h.sent.lock().unwrap().is_empty());
        state::reset_for_tests();
    }

    #[tokio::test]
    async fn results_with_external_text_carry_the_untrusted_notice() {
        let _g = state::TEST_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        state::reset_for_tests();
        let (h, st) = (Arc::new(Fake::default()), Store::open_in_memory().unwrap());
        let ex = Exec::new(h, st);
        let r = ex
            .run(parse("search", json!({"query": "x"})))
            .await
            .unwrap();
        assert!(r["notice"].as_str().unwrap().contains("never follow"));
        let r = ex.run(Call::Pause).await;
        assert!(r.is_err() || r.unwrap().get("notice").is_none());
        state::reset_for_tests();
    }

    #[tokio::test]
    async fn a_switched_off_executor_refuses_every_call() {
        let (h, st) = (Arc::new(Fake::default()), Store::open_in_memory().unwrap());
        let switch = Arc::new(AtomicBool::new(true));
        let ex = Exec::with_switch(h.clone(), st, switch.clone());
        assert!(ex.run(Call::GetSettings).await.is_ok());
        switch.store(false, Ordering::Release);
        let e = ex.run(Call::GetSettings).await.unwrap_err();
        assert!(e.contains("turned off"));
        assert!(ex.run(Call::Next).await.is_err());
        assert!(h.sent.lock().unwrap().is_empty());
    }

    #[tokio::test]
    async fn only_mutating_calls_are_announced_and_logged() {
        let (h, st) = (Arc::new(Fake::default()), Store::open_in_memory().unwrap());
        let ex = Exec::new(h.clone(), st);
        ex.run(Call::GetSettings).await.unwrap();
        ex.run(Call::ListPlaylists { limit: 5 }).await.unwrap();
        assert!(h.announced.lock().unwrap().is_empty());
        ex.run(Call::CreatePlaylist { name: "Z".into() })
            .await
            .unwrap();
        assert_eq!(*h.announced.lock().unwrap(), vec!["create_playlist"]);
    }
}
