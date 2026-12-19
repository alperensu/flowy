//! Local music library catalog: registered folders ("roots"), the files indexed under them and
//! the artwork extracted from them. Files stay where they are; the store only keeps what the
//! scanner read (see the `flowy-local` crate). A track is a normal `Track` with provider
//! `"local"` and a UUID `id`, so playlists, likes and history reuse the existing tables.

use std::path::{Component, Path};

use anyhow::{Context, bail};
use flowy_plugin_api::{AlbumRef, ArtistRef, Thumbnail, Track};
use rusqlite::{OptionalExtension, Row, params};

use crate::Store;

/// `Track::provider` of every local file.
pub const LOCAL_PROVIDER: &str = "local";
/// Largest side of a stored thumbnail.
pub const LOCAL_COVER_MAX_PX: u32 = 512;
/// Prefix of `Thumbnail::url` for a local cover; the rest is the `cover_key`. It is not a
/// fetchable URL: the UI resolves it against the cover cache directory.
pub const LOCAL_COVER_URL_PREFIX: &str = "local-cover:";

/// `local_roots.state`: scanned and played normally.
pub const ROOT_ACTIVE: &str = "active";

/// A folder the user added to the library.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LocalRoot {
    pub id: String,
    /// Canonical absolute path, UTF-8.
    pub path: String,
    pub display_name: String,
    pub state: String,
    pub added_at: i64,
    /// Unix seconds of the last scan that finished without error or cancellation.
    pub last_complete_scan_at: Option<i64>,
    /// Identity of the folder at registration (volume + file id); a root that no longer has it
    /// (replaced by a junction, say) is refused.
    pub identity: Option<String>,
}

/// One indexed file.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LocalTrackRecord {
    /// UUID; the `Track::id`.
    pub id: String,
    pub root_id: String,
    /// Path below the root, `/`-separated, never `..`.
    pub rel_path: String,
    pub size_bytes: u64,
    pub mtime_ms: i64,
    /// `mp3`, `flac`, `m4a`, `ogg`, `opus` or `wav`.
    pub container: String,
    pub duration_ms: Option<u64>,
    pub title: String,
    pub artists: Vec<String>,
    pub album: Option<String>,
    pub album_artist: Option<String>,
    pub disc_no: Option<u32>,
    pub track_no: Option<u32>,
    pub year: Option<u32>,
    /// Digest of the tags, used to recognise a moved file.
    pub tag_sig: String,
    /// Key of the thumbnail in `local_artwork` and the cover cache.
    pub cover_key: Option<String>,
    /// The file system's own id of the file (volume + file id), when it gives a usable one.
    /// The same id at another path is the same file, moved.
    pub native_file_key: Option<String>,
    /// False once a complete scan no longer found the file.
    pub available: bool,
}

impl LocalTrackRecord {
    /// The shared track shape. The path never leaves the store: callers open the file through
    /// the track id.
    pub fn to_track(&self) -> Track {
        Track {
            provider: LOCAL_PROVIDER.to_string(),
            id: self.id.clone(),
            title: self.title.clone(),
            artists: self
                .artists
                .iter()
                .map(|name| ArtistRef {
                    id: None,
                    name: name.clone(),
                })
                .collect(),
            album: self.album.as_ref().map(|name| AlbumRef {
                id: String::new(),
                name: name.clone(),
            }),
            duration_ms: self.duration_ms,
            thumbnails: self
                .cover_key
                .iter()
                .map(|key| Thumbnail {
                    url: format!("{LOCAL_COVER_URL_PREFIX}{key}"),
                    width: LOCAL_COVER_MAX_PX,
                    height: LOCAL_COVER_MAX_PX,
                })
                .collect(),
            explicit: false,
            view_count: None,
        }
    }
}

/// What the scanner needs to know about an existing row to decide whether to re-read a file.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LocalTrackIndex {
    pub id: String,
    pub rel_path: String,
    pub size_bytes: u64,
    pub mtime_ms: i64,
    pub tag_sig: String,
    pub available: bool,
    pub title: String,
    pub artists: Vec<String>,
    pub album: Option<String>,
    pub duration_ms: Option<u64>,
    pub native_file_key: Option<String>,
}

/// A row of the whole library listing: the record and when it was first seen.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LocalListRow {
    pub record: LocalTrackRecord,
    pub added_at: i64,
}

/// Where a track's file lives, for the safe opener.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LocalTrackLocation {
    pub root_id: String,
    pub root_path: String,
    pub root_identity: Option<String>,
    pub rel_path: String,
    pub available: bool,
    pub size_bytes: u64,
}

/// Thumbnail metadata (the image itself lives in the cover cache directory).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LocalArtwork {
    pub cover_key: String,
    pub width: u32,
    pub height: u32,
    pub mime: String,
    pub byte_count: u64,
}

/// Lowercases and folds Turkish and common Latin diacritics so "Şarkı" matches "sarki".
pub fn normalize_search_text(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    for ch in text.chars() {
        match ch {
            'İ' | 'I' | 'ı' | 'i' => out.push('i'),
            'ç' | 'Ç' => out.push('c'),
            'ğ' | 'Ğ' => out.push('g'),
            'ö' | 'Ö' => out.push('o'),
            'ş' | 'Ş' => out.push('s'),
            'ü' | 'Ü' => out.push('u'),
            // Combining marks left from decomposed text.
            '\u{300}'..='\u{36f}' => {}
            _ => out.extend(ch.to_lowercase()),
        }
    }
    out
}

fn search_text(record: &LocalTrackRecord) -> String {
    let mut parts = vec![record.title.as_str()];
    parts.extend(record.artists.iter().map(String::as_str));
    parts.extend(record.album.as_deref());
    parts.extend(record.album_artist.as_deref());
    normalize_search_text(&parts.join(" "))
}

fn comparable(path: &Path) -> Vec<String> {
    path.components()
        .filter_map(|c| match c {
            Component::CurDir => None,
            other => {
                let s = other.as_os_str().to_string_lossy().into_owned();
                Some(if cfg!(windows) { s.to_lowercase() } else { s })
            }
        })
        .collect()
}

/// `content://<yetkili>/tree/<kodlanmış belge kimliği>[/document/…]` → (yetkili, çözülmüş kimlik).
fn saf_tree(p: &str) -> Option<(String, String)> {
    let rest = p.strip_prefix("content://")?;
    let (authority, tail) = rest.split_once('/')?;
    let id = tail.strip_prefix("tree/")?.split('/').next()?;
    let bytes = id.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'%'
            && i + 3 <= bytes.len()
            && let Some(v) = std::str::from_utf8(&bytes[i + 1..i + 3])
                .ok()
                .and_then(|h| u8::from_str_radix(h, 16).ok())
        {
            out.push(v);
            i += 3;
        } else {
            out.push(bytes[i]);
            i += 1;
        }
    }
    Some((
        authority.to_ascii_lowercase(),
        String::from_utf8_lossy(&out).into_owned(),
    ))
}

/// `parent` belge kimliği `child` ile aynı ya da onun üstü mü (yol benzeri kimlikler: `a:b/c`).
fn doc_id_contains(parent: &str, child: &str) -> bool {
    child == parent
        || child.strip_prefix(parent).is_some_and(|rest| {
            parent.ends_with(':') || parent.ends_with('/') || rest.starts_with('/')
        })
}

/// True when one path contains the other or they are the same folder (component-wise; case
/// folded on Windows). Inputs are expected to be canonical already. SAF ağaçları (`content://…`)
/// sağlayıcı ve belge kimliğiyle karşılaştırılır; masaüstü yolu ile SAF ağacı örtüşmez.
pub fn local_paths_overlap(a: &str, b: &str) -> bool {
    match (saf_tree(a), saf_tree(b)) {
        (Some((aa, ai)), Some((ba, bi))) => {
            return aa == ba && (doc_id_contains(&ai, &bi) || doc_id_contains(&bi, &ai));
        }
        (None, None) => {}
        _ => return false,
    }
    let (a, b) = (comparable(Path::new(a)), comparable(Path::new(b)));
    let n = a.len().min(b.len());
    a[..n] == b[..n]
}

fn root_from_row(r: &Row) -> rusqlite::Result<LocalRoot> {
    Ok(LocalRoot {
        id: r.get(0)?,
        path: r.get(1)?,
        display_name: r.get(2)?,
        state: r.get(3)?,
        added_at: r.get(4)?,
        last_complete_scan_at: r.get(5)?,
        identity: r.get(6)?,
    })
}

pub(crate) const TRACK_COLUMNS: &str = "id, root_id, rel_path, size_bytes, mtime_ms, container, duration_ms, \
     title, artists_json, album, album_artist, disc_no, track_no, year, tag_sig, cover_key, \
     availability, native_file_key";

pub(crate) fn track_from_row(r: &Row) -> rusqlite::Result<LocalTrackRecord> {
    let artists_json: String = r.get(8)?;
    let artists: Vec<String> = serde_json::from_str(&artists_json).unwrap_or_default();
    let availability: String = r.get(16)?;
    Ok(LocalTrackRecord {
        id: r.get(0)?,
        root_id: r.get(1)?,
        rel_path: r.get(2)?,
        size_bytes: r.get::<_, i64>(3)?.max(0) as u64,
        mtime_ms: r.get(4)?,
        container: r.get(5)?,
        duration_ms: r.get::<_, Option<i64>>(6)?.map(|v| v.max(0) as u64),
        title: r.get(7)?,
        artists,
        album: r.get(9)?,
        album_artist: r.get(10)?,
        disc_no: r.get::<_, Option<i64>>(11)?.map(|v| v as u32),
        track_no: r.get::<_, Option<i64>>(12)?.map(|v| v as u32),
        year: r.get::<_, Option<i64>>(13)?.map(|v| v as u32),
        tag_sig: r.get(14)?,
        cover_key: r.get(15)?,
        native_file_key: r.get(17)?,
        available: availability == "available",
    })
}

fn like_escape(token: &str) -> String {
    let mut out = String::from("%");
    for ch in token.chars() {
        if matches!(ch, '%' | '_' | '\\') {
            out.push('\\');
        }
        out.push(ch);
    }
    out.push('%');
    out
}

fn check_gen(tx: &rusqlite::Transaction, root_id: &str, generation: i64) -> anyhow::Result<()> {
    let current: Option<i64> = tx
        .query_row(
            "SELECT scan_gen FROM local_roots WHERE id = ?1",
            [root_id],
            |r| r.get(0),
        )
        .optional()?;
    if current != Some(generation) {
        bail!("tarama geçersiz: klasör kaldırıldı ya da başka bir tarama başladı");
    }
    Ok(())
}

fn upsert_in(
    tx: &rusqlite::Transaction,
    records: &[LocalTrackRecord],
    now: i64,
) -> anyhow::Result<()> {
    for rec in records {
        tx.execute(
            "UPDATE local_tracks SET rel_path = char(1) || 'aside:' || id, availability = 'missing'
             WHERE root_id = ?1 AND rel_path = ?2 AND id <> ?3",
            params![rec.root_id, rec.rel_path, rec.id],
        )?;
        let artists_json = serde_json::to_string(&rec.artists)?;
        tx.execute(
            "INSERT INTO local_tracks (id, root_id, rel_path, size_bytes, mtime_ms, container,
                 duration_ms, title, artists_json, album, album_artist, disc_no, track_no, year,
                 search_text, tag_sig, cover_key, availability, first_seen_at, updated_at,
                 native_file_key)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12, ?13, ?14, ?15, ?16,
                 ?17, 'available', ?18, ?18, ?19)
             ON CONFLICT(id) DO UPDATE SET
                 rel_path = excluded.rel_path, size_bytes = excluded.size_bytes,
                 mtime_ms = excluded.mtime_ms, container = excluded.container,
                 duration_ms = excluded.duration_ms, title = excluded.title,
                 artists_json = excluded.artists_json, album = excluded.album,
                 album_artist = excluded.album_artist, disc_no = excluded.disc_no,
                 track_no = excluded.track_no, year = excluded.year,
                 search_text = excluded.search_text, tag_sig = excluded.tag_sig,
                 cover_key = excluded.cover_key, availability = 'available',
                 native_file_key = excluded.native_file_key,
                 updated_at = excluded.updated_at",
            params![
                rec.id,
                rec.root_id,
                rec.rel_path,
                rec.size_bytes as i64,
                rec.mtime_ms,
                rec.container,
                rec.duration_ms.map(|v| v as i64),
                rec.title,
                artists_json,
                rec.album,
                rec.album_artist,
                rec.disc_no.map(i64::from),
                rec.track_no.map(i64::from),
                rec.year.map(i64::from),
                search_text(rec),
                rec.tag_sig,
                rec.cover_key,
                now,
                rec.native_file_key,
            ],
        )
        .with_context(|| format!("yerel parça yazılamadı: {}", rec.rel_path))?;
    }
    Ok(())
}

impl Store {
    /// Registers a folder. `path` must already be canonical; a folder that is the same as, inside
    /// or above an existing root is refused so no file is indexed twice.
    pub fn add_local_root(
        &self,
        id: &str,
        path: &str,
        display_name: &str,
        identity: Option<&str>,
    ) -> anyhow::Result<LocalRoot> {
        let now = self.now();
        let mut conn = self.conn();
        let tx = conn.transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)?;
        let existing: Vec<String> = tx
            .prepare("SELECT path FROM local_roots")?
            .query_map([], |r| r.get(0))?
            .collect::<Result<_, _>>()?;
        if existing.iter().any(|p| local_paths_overlap(p, path)) {
            bail!("bu klasör zaten kitaplıkta ya da başka bir kitaplık klasörüyle iç içe");
        }
        tx.execute(
            "INSERT INTO local_roots (id, path, display_name, state, added_at, identity)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6)",
            params![id, path, display_name, ROOT_ACTIVE, now, identity],
        )?;
        tx.commit()?;
        Ok(LocalRoot {
            id: id.to_string(),
            path: path.to_string(),
            display_name: display_name.to_string(),
            state: ROOT_ACTIVE.to_string(),
            added_at: now,
            last_complete_scan_at: None,
            identity: identity.map(str::to_string),
        })
    }

    pub fn local_roots(&self) -> anyhow::Result<Vec<LocalRoot>> {
        let conn = self.conn();
        let mut stmt = conn.prepare(
            "SELECT id, path, display_name, state, added_at, last_complete_scan_at, identity
             FROM local_roots ORDER BY added_at, id",
        )?;
        Ok(stmt
            .query_map([], root_from_row)?
            .collect::<Result<_, _>>()?)
    }

    pub fn local_root(&self, id: &str) -> anyhow::Result<Option<LocalRoot>> {
        Ok(self
            .conn()
            .query_row(
                "SELECT id, path, display_name, state, added_at, last_complete_scan_at, identity
                 FROM local_roots WHERE id = ?1",
                [id],
                root_from_row,
            )
            .optional()?)
    }

    /// Removes a root and its indexed files (not the files on disk). Tracks already saved in
    /// playlists, likes or history keep their snapshots.
    pub fn remove_local_root(&self, id: &str) -> anyhow::Result<bool> {
        Ok(self
            .conn()
            .execute("DELETE FROM local_roots WHERE id = ?1", [id])?
            > 0)
    }

    /// Existing rows of a root, for the scanner.
    pub fn local_track_index(&self, root_id: &str) -> anyhow::Result<Vec<LocalTrackIndex>> {
        let conn = self.conn();
        let mut stmt = conn.prepare(
            "SELECT id, rel_path, size_bytes, mtime_ms, tag_sig, availability, title,
                    artists_json, album, duration_ms, native_file_key
             FROM local_tracks WHERE root_id = ?1",
        )?;
        Ok(stmt
            .query_map([root_id], |r| {
                Ok(LocalTrackIndex {
                    title: r.get(6)?,
                    artists: serde_json::from_str(&r.get::<_, String>(7)?).unwrap_or_default(),
                    album: r.get(8)?,
                    duration_ms: r.get::<_, Option<i64>>(9)?.map(|v| v.max(0) as u64),
                    native_file_key: r.get(10)?,
                    id: r.get(0)?,
                    rel_path: r.get(1)?,
                    size_bytes: r.get::<_, i64>(2)?.max(0) as u64,
                    mtime_ms: r.get(3)?,
                    tag_sig: r.get(4)?,
                    available: r.get::<_, String>(5)? == "available",
                })
            })?
            .collect::<Result<_, _>>()?)
    }

    /// Inserts or updates rows by id in one transaction; the file counts as present. A row that
    /// moves onto the path of another row (same root) pushes that row aside so the unique path
    /// stays unique; that row becomes `missing`.
    pub fn local_upsert_tracks(&self, records: &[LocalTrackRecord]) -> anyhow::Result<()> {
        if records.is_empty() {
            return Ok(());
        }
        let now = self.now();
        let mut conn = self.conn();
        let tx = conn.transaction()?;
        upsert_in(&tx, records, now)?;
        tx.commit()?;
        Ok(())
    }

    /// Starts a scan of a root: bumps and returns its scan generation. Writes of an older scan
    /// (another process or connection) fail the generation check afterwards.
    pub fn local_begin_scan(&self, root_id: &str) -> anyhow::Result<i64> {
        let conn = self.conn();
        let generation: Option<i64> = conn
            .query_row(
                "UPDATE local_roots SET scan_gen = scan_gen + 1 WHERE id = ?1 RETURNING scan_gen",
                [root_id],
                |r| r.get(0),
            )
            .optional()?;
        generation.ok_or_else(|| anyhow::anyhow!("kitaplık klasörü bulunamadı"))
    }

    /// Like [`Store::local_upsert_tracks`] for one scan: refused when another scan of the root
    /// started meanwhile.
    pub fn local_write_scan_batch(
        &self,
        root_id: &str,
        generation: i64,
        records: &[LocalTrackRecord],
    ) -> anyhow::Result<()> {
        let now = self.now();
        let mut conn = self.conn();
        let tx = conn.transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)?;
        check_gen(&tx, root_id, generation)?;
        upsert_in(&tx, records, now)?;
        tx.commit()?;
        Ok(())
    }

    /// The single final step of a complete, successful, uncancelled scan, in one transaction:
    /// writes the rows whose identity was decided at the end (`records`, moves included), marks
    /// `reappeared` files available, marks `missing_ids` missing (kept, so playlists still show
    /// them) and records the scan time. Nothing else may change missing state.
    /// `should_abort` is asked inside the transaction, as the last step before any change; when
    /// it says yes nothing is written and `Ok(false)` is returned.
    pub fn local_commit_scan(
        &self,
        root_id: &str,
        generation: i64,
        records: &[LocalTrackRecord],
        reappeared: &[String],
        missing_ids: &[String],
        should_abort: &dyn Fn() -> bool,
    ) -> anyhow::Result<bool> {
        let now = self.now();
        let mut conn = self.conn();
        let tx = conn.transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)?;
        check_gen(&tx, root_id, generation)?;
        if should_abort() {
            return Ok(false);
        }
        // Missing first: a moved row's old state must not hide the new path's owner.
        for id in missing_ids {
            tx.execute(
                "UPDATE local_tracks SET availability = 'missing' WHERE id = ?1 AND root_id = ?2",
                params![id, root_id],
            )?;
        }
        upsert_in(&tx, records, now)?;
        for id in reappeared {
            tx.execute(
                "UPDATE local_tracks SET availability = 'available' WHERE id = ?1 AND root_id = ?2",
                params![id, root_id],
            )?;
        }
        tx.execute(
            "UPDATE local_roots SET last_complete_scan_at = ?2 WHERE id = ?1",
            params![root_id, now],
        )?;
        tx.commit()?;
        Ok(true)
    }

    /// Stores the file system's file id for rows that have none yet (rows written before the id
    /// was kept). Rows that already have one are never overwritten here.
    pub fn local_fill_file_keys(
        &self,
        root_id: &str,
        keys: &[(String, String)],
    ) -> anyhow::Result<()> {
        if keys.is_empty() {
            return Ok(());
        }
        let mut conn = self.conn();
        let tx = conn.transaction()?;
        {
            let mut stmt = tx.prepare(
                "UPDATE local_tracks SET native_file_key = ?3
                 WHERE id = ?1 AND root_id = ?2 AND native_file_key IS NULL",
            )?;
            for (id, key) in keys {
                stmt.execute(params![id, root_id, key])?;
            }
        }
        tx.commit()?;
        Ok(())
    }

    /// Marks rows present again (an unchanged file seen by the scan).
    pub fn local_mark_available(&self, ids: &[String]) -> anyhow::Result<()> {
        self.local_set_availability(ids, "available")
    }

    fn local_set_availability(&self, ids: &[String], value: &str) -> anyhow::Result<()> {
        if ids.is_empty() {
            return Ok(());
        }
        let mut conn = self.conn();
        let tx = conn.transaction()?;
        {
            let mut stmt = tx.prepare("UPDATE local_tracks SET availability = ?2 WHERE id = ?1")?;
            for id in ids {
                stmt.execute(params![id, value])?;
            }
        }
        tx.commit()?;
        Ok(())
    }

    pub fn local_track(&self, id: &str) -> anyhow::Result<Option<LocalTrackRecord>> {
        Ok(self
            .conn()
            .query_row(
                &format!("SELECT {TRACK_COLUMNS} FROM local_tracks WHERE id = ?1"),
                [id],
                track_from_row,
            )
            .optional()?)
    }

    /// Root path and relative path of a track; `None` for an unknown id.
    pub fn local_track_location(&self, id: &str) -> anyhow::Result<Option<LocalTrackLocation>> {
        Ok(self
            .conn()
            .query_row(
                "SELECT t.root_id, r.path, t.rel_path, t.availability, t.size_bytes, r.identity
                 FROM local_tracks t JOIN local_roots r ON r.id = t.root_id WHERE t.id = ?1",
                [id],
                |r| {
                    Ok(LocalTrackLocation {
                        root_id: r.get(0)?,
                        root_path: r.get(1)?,
                        rel_path: r.get(2)?,
                        available: r.get::<_, String>(3)? == "available",
                        size_bytes: r.get::<_, i64>(4)?.max(0) as u64,
                        root_identity: r.get(5)?,
                    })
                },
            )
            .optional()?)
    }

    /// A page of the library (all roots, or one), ordered by album artist/album/disc/track/title.
    pub fn local_tracks_page(
        &self,
        root_id: Option<&str>,
        offset: usize,
        limit: usize,
    ) -> anyhow::Result<Vec<LocalTrackRecord>> {
        let conn = self.conn();
        let mut stmt = conn.prepare(&format!(
            "SELECT {TRACK_COLUMNS} FROM local_tracks
             WHERE (?1 IS NULL OR root_id = ?1) AND availability = 'available'
             ORDER BY lower(coalesce(album_artist, artists_json)), lower(coalesce(album, '')),
                      coalesce(disc_no, 0), coalesce(track_no, 0), lower(title), id
             LIMIT ?2 OFFSET ?3"
        ))?;
        Ok(stmt
            .query_map(
                params![root_id, limit as i64, offset as i64],
                track_from_row,
            )?
            .collect::<Result<_, _>>()?)
    }

    /// Available tracks whose title, artist or album start a word with every word of `query`
    /// (FTS5 prefix match on the normalised text).
    pub fn local_search(&self, query: &str, limit: usize) -> anyhow::Result<Vec<LocalTrackRecord>> {
        let normalized = normalize_search_text(query);
        let terms: Vec<String> = normalized
            .split_whitespace()
            .filter(|t| t.chars().any(char::is_alphanumeric))
            .take(8)
            .map(|t| format!("\"{}\"*", t.replace('"', "\"\"")))
            .collect();
        if normalized.split_whitespace().next().is_none() {
            return Ok(Vec::new());
        }
        let sql = format!(
            "SELECT {TRACK_COLUMNS} FROM local_tracks
             WHERE rowid IN (SELECT rowid FROM local_search WHERE local_search MATCH ?1)
               AND availability = 'available'
             ORDER BY lower(title), id LIMIT {}",
            limit.min(500)
        );
        let conn = self.conn();
        let mut stmt = conn.prepare(&sql)?;
        let mut out: Vec<LocalTrackRecord> = if terms.is_empty() {
            Vec::new()
        } else {
            stmt.query_map([terms.join(" ")], track_from_row)?
                .collect::<Result<_, _>>()?
        };
        let limit = limit.min(500);
        if out.len() < limit {
            // Substring fallback (the index matches word starts only).
            let tokens: Vec<&str> = normalized.split_whitespace().take(8).collect();
            let clause = (0..tokens.len())
                .map(|i| format!("search_text LIKE ?{} ESCAPE '\\'", i + 1))
                .collect::<Vec<_>>()
                .join(" AND ");
            let sql = format!(
                "SELECT {TRACK_COLUMNS} FROM local_tracks
                 WHERE availability = 'available' AND {clause}
                 ORDER BY lower(title), id LIMIT {limit}"
            );
            let patterns: Vec<String> = tokens.iter().map(|t| like_escape(t)).collect();
            let mut stmt = conn.prepare(&sql)?;
            let extra: Vec<LocalTrackRecord> = stmt
                .query_map(rusqlite::params_from_iter(patterns.iter()), track_from_row)?
                .collect::<Result<_, _>>()?;
            for rec in extra {
                if out.len() >= limit {
                    break;
                }
                if !out.iter().any(|r| r.id == rec.id) {
                    out.push(rec);
                }
            }
        }
        Ok(out)
    }

    /// Every indexed file of the library, available or missing, with the time it was first
    /// seen (unix seconds). The library page lists them all and dims the missing ones.
    pub fn local_all_tracks(&self) -> anyhow::Result<Vec<LocalListRow>> {
        let conn = self.conn();
        let mut stmt = conn.prepare(&format!(
            "SELECT {TRACK_COLUMNS}, first_seen_at FROM local_tracks \
             ORDER BY first_seen_at DESC, rowid DESC"
        ))?;
        Ok(stmt
            .query_map([], |r| {
                Ok(LocalListRow {
                    record: track_from_row(r)?,
                    added_at: r.get(18)?,
                })
            })?
            .collect::<Result<_, _>>()?)
    }

    /// Number of available files over all roots.
    pub fn local_available_count(&self) -> anyhow::Result<u64> {
        let n: i64 = self.conn().query_row(
            "SELECT count(*) FROM local_tracks WHERE availability = 'available'",
            [],
            |r| r.get(0),
        )?;
        Ok(n.max(0) as u64)
    }

    /// Ids of the files a complete scan no longer found (the UI dims and explains them).
    pub fn local_unavailable_ids(&self) -> anyhow::Result<Vec<String>> {
        let conn = self.conn();
        let mut stmt =
            conn.prepare("SELECT id FROM local_tracks WHERE availability <> 'available'")?;
        Ok(stmt
            .query_map([], |r| r.get(0))?
            .collect::<Result<_, _>>()?)
    }

    /// (available, missing) counts of one root.
    pub fn local_root_counts(&self, root_id: &str) -> anyhow::Result<(u64, u64)> {
        let conn = self.conn();
        let (a, m): (i64, i64) = conn.query_row(
            "SELECT coalesce(sum(availability = 'available'), 0),
                    coalesce(sum(availability <> 'available'), 0)
             FROM local_tracks WHERE root_id = ?1",
            [root_id],
            |r| Ok((r.get(0)?, r.get(1)?)),
        )?;
        Ok((a.max(0) as u64, m.max(0) as u64))
    }

    pub fn local_put_artwork(&self, art: &LocalArtwork) -> anyhow::Result<()> {
        self.conn().execute(
            "INSERT INTO local_artwork (cover_key, width, height, mime, byte_count)
             VALUES (?1, ?2, ?3, ?4, ?5)
             ON CONFLICT(cover_key) DO UPDATE SET width = excluded.width,
                 height = excluded.height, mime = excluded.mime, byte_count = excluded.byte_count",
            params![
                art.cover_key,
                art.width,
                art.height,
                art.mime,
                art.byte_count as i64
            ],
        )?;
        Ok(())
    }

    pub fn local_artwork(&self, cover_key: &str) -> anyhow::Result<Option<LocalArtwork>> {
        Ok(self
            .conn()
            .query_row(
                "SELECT cover_key, width, height, mime, byte_count FROM local_artwork
                 WHERE cover_key = ?1",
                [cover_key],
                |r| {
                    Ok(LocalArtwork {
                        cover_key: r.get(0)?,
                        width: r.get(1)?,
                        height: r.get(2)?,
                        mime: r.get(3)?,
                        byte_count: r.get::<_, i64>(4)?.max(0) as u64,
                    })
                },
            )
            .optional()?)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn record(id: &str, root: &str, rel: &str, title: &str) -> LocalTrackRecord {
        LocalTrackRecord {
            id: id.into(),
            root_id: root.into(),
            rel_path: rel.into(),
            size_bytes: 10,
            mtime_ms: 5,
            container: "mp3".into(),
            duration_ms: Some(1000),
            title: title.into(),
            artists: vec!["Sanatçı".into()],
            album: Some("Albüm".into()),
            album_artist: None,
            disc_no: None,
            track_no: Some(1),
            year: Some(2020),
            tag_sig: "sig".into(),
            cover_key: None,
            native_file_key: None,
            available: true,
        }
    }

    #[test]
    fn overlap_detects_same_nested_and_parent() {
        assert!(local_paths_overlap("C:/Müzik", "C:/Müzik/Rock"));
        assert!(local_paths_overlap("C:/Müzik/Rock", "C:/Müzik"));
        assert!(local_paths_overlap("C:/Müzik", "C:/Müzik"));
        assert!(!local_paths_overlap("C:/Müzik", "C:/Müzik2"));
        assert!(!local_paths_overlap("C:/Müzik/A", "C:/Müzik/B"));
    }

    #[test]
    fn saf_trees_overlap_by_document_id() {
        let a = "content://com.android.externalstorage.documents/tree/primary%3AMusic";
        let nested = "content://com.android.externalstorage.documents/tree/primary%3AMusic%2FAlbum";
        let sibling = "content://com.android.externalstorage.documents/tree/primary%3AMusic2";
        let volume = "content://com.android.externalstorage.documents/tree/primary%3A";
        let other = "content://com.other.provider/tree/primary%3AMusic%2FAlbum";
        assert!(local_paths_overlap(a, nested));
        assert!(local_paths_overlap(nested, a));
        assert!(local_paths_overlap(a, a));
        assert!(local_paths_overlap(volume, a));
        assert!(!local_paths_overlap(a, sibling));
        assert!(!local_paths_overlap(a, other));
        // Masaüstü yolu ile SAF ağacı karşılaştırılmaz.
        assert!(!local_paths_overlap(a, "C:/Müzik"));
    }

    #[test]
    fn nested_saf_root_is_refused() {
        let store = Store::open_in_memory().unwrap();
        let parent = "content://p.documents/tree/primary%3AMusic";
        let child = "content://p.documents/tree/primary%3AMusic%2FAlbum";
        store.add_local_root("r1", parent, "Müzik", None).unwrap();
        assert!(store.add_local_root("r2", child, "Albüm", None).is_err());
    }

    #[test]
    fn roots_reject_overlap_and_cascade_tracks() {
        let store = Store::open_in_memory().unwrap();
        store
            .add_local_root("r1", "C:/Müzik", "Müzik", None)
            .unwrap();
        assert!(
            store
                .add_local_root("r2", "C:/Müzik/Rock", "x", None)
                .is_err()
        );
        assert!(store.add_local_root("r3", "C:/Müzik", "x", None).is_err());
        store
            .add_local_root("r4", "D:/Diğer", "Diğer", None)
            .unwrap();
        store
            .local_upsert_tracks(&[record("t1", "r1", "a.mp3", "Şarkı")])
            .unwrap();
        assert_eq!(store.local_roots().unwrap().len(), 2);
        assert!(store.remove_local_root("r1").unwrap());
        assert!(store.local_track("t1").unwrap().is_none());
    }

    #[test]
    fn upsert_search_and_missing() {
        let store = Store::open_in_memory().unwrap();
        store.add_local_root("r1", "C:/M", "M", None).unwrap();
        store
            .local_upsert_tracks(&[
                record("t1", "r1", "a.mp3", "Güneş Doğarken"),
                record("t2", "r1", "b.mp3", "100% Yağmur_"),
            ])
            .unwrap();
        let hit = store.local_search("gunes dogar", 10).unwrap();
        assert_eq!(hit.len(), 1);
        assert_eq!(hit[0].id, "t1");
        // LIKE wildcards in the query are literal.
        assert_eq!(store.local_search("100%", 10).unwrap().len(), 1);
        // Substring fallback: a literal `%` or `_` matches only where it really occurs.
        assert_eq!(store.local_search("%", 10).unwrap().len(), 1);
        assert_eq!(store.local_search("_", 10).unwrap().len(), 1);
        assert_eq!(store.local_search("gunes", 10).unwrap().len(), 1);
        assert_eq!(
            store.local_search("nes dog", 10).unwrap().len(),
            1,
            "middle of words"
        );
        assert!(store.local_search("\"", 10).unwrap().is_empty());
        assert_eq!(store.local_search("yag", 10).unwrap().len(), 1, "prefix");
        assert!(store.local_search("   ", 10).unwrap().is_empty());

        let generation = store.local_begin_scan("r1").unwrap();
        store
            .local_commit_scan("r1", generation, &[], &[], &["t2".to_string()], &|| false)
            .unwrap();
        assert!(!store.local_track("t2").unwrap().unwrap().available);
        assert!(store.local_search("yagmur", 10).unwrap().is_empty());
        assert_eq!(store.local_tracks_page(None, 0, 10).unwrap().len(), 1);
        assert_eq!(store.local_root_counts("r1").unwrap(), (1, 1));
        assert!(
            store
                .local_root("r1")
                .unwrap()
                .unwrap()
                .last_complete_scan_at
                .is_some()
        );
    }

    #[test]
    fn a_stale_scan_generation_cannot_write() {
        let store = Store::open_in_memory().unwrap();
        store.add_local_root("r1", "C:/M", "M", None).unwrap();
        let old = store.local_begin_scan("r1").unwrap();
        let new = store.local_begin_scan("r1").unwrap();
        let rec = record("t1", "r1", "a.mp3", "Bir");
        assert!(
            store
                .local_write_scan_batch("r1", old, std::slice::from_ref(&rec))
                .is_err()
        );
        assert!(
            store
                .local_commit_scan("r1", old, &[], &[], &[], &|| false)
                .is_err()
        );
        store.local_write_scan_batch("r1", new, &[rec]).unwrap();
        assert!(store.local_track("t1").unwrap().is_some());
    }

    #[test]
    fn an_aborted_commit_writes_nothing() {
        let store = Store::open_in_memory().unwrap();
        store.add_local_root("r1", "C:/M", "M", None).unwrap();
        store
            .local_upsert_tracks(&[record("t1", "r1", "a.mp3", "Bir")])
            .unwrap();
        let generation = store.local_begin_scan("r1").unwrap();
        let done = store
            .local_commit_scan("r1", generation, &[], &[], &["t1".to_string()], &|| true)
            .unwrap();
        assert!(!done);
        assert!(store.local_track("t1").unwrap().unwrap().available);
        assert!(
            store
                .local_root("r1")
                .unwrap()
                .unwrap()
                .last_complete_scan_at
                .is_none()
        );
    }

    #[test]
    fn the_search_index_follows_updates_and_deletes() {
        let store = Store::open_in_memory().unwrap();
        store.add_local_root("r1", "C:/M", "M", None).unwrap();
        store
            .local_upsert_tracks(&[record("t1", "r1", "a.mp3", "Eski Ad")])
            .unwrap();
        store
            .local_upsert_tracks(&[record("t1", "r1", "a.mp3", "Yeni Ad")])
            .unwrap();
        assert!(store.local_search("eski", 5).unwrap().is_empty());
        assert_eq!(store.local_search("yeni", 5).unwrap().len(), 1);
        store.remove_local_root("r1").unwrap();
        assert!(store.local_search("yeni", 5).unwrap().is_empty());
    }

    #[test]
    fn move_keeps_id_and_displaces_path_owner() {
        let store = Store::open_in_memory().unwrap();
        store.add_local_root("r1", "C:/M", "M", None).unwrap();
        store
            .local_upsert_tracks(&[
                record("t1", "r1", "a.mp3", "Bir"),
                record("t2", "r1", "b.mp3", "İki"),
            ])
            .unwrap();
        // t1 moves onto t2's path.
        store
            .local_upsert_tracks(&[record("t1", "r1", "b.mp3", "Bir")])
            .unwrap();
        let loc = store.local_track_location("t1").unwrap().unwrap();
        assert_eq!(loc.rel_path, "b.mp3");
        let t2 = store.local_track("t2").unwrap().unwrap();
        assert!(!t2.available);
        assert_ne!(t2.rel_path, "b.mp3");
    }

    #[test]
    fn track_shape_hides_the_path() {
        let mut rec = record("t1", "r1", "gizli/a.mp3", "Bir");
        rec.cover_key = Some("abc".into());
        let track = rec.to_track();
        assert_eq!(track.provider, "local");
        assert_eq!(track.thumbnails[0].url, "local-cover:abc");
        assert!(!serde_json::to_string(&track).unwrap().contains("gizli"));
    }
}
