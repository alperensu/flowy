//! Beğeni kaydı (`liked`). Yerel anahtar `provider:id`; ortak anahtar `yt:{video}` ya da
//! bilgisayarın dosyası için `file:{bilgisayar}:{uuid}`. Başka hiçbir şarkı eşitlenmez: telefonun
//! kendi dosyaları ve başka bilgisayarların dosyaları yerelde kalır.

use flowy_plugin_api::{AlbumRef, ArtistRef, Track};
use rusqlite::{Connection, OptionalExtension, Transaction, params};
use serde::{Deserialize, Serialize};
use serde_json::Value;

use super::{Ctx, Kind, Needs, Read, Role, Written};
use crate::lan::{LAN_PROVIDER, is_uuid_like, lan_track_id, split_lan_track_id};
use crate::local_library::LOCAL_PROVIDER;
use crate::text::safe_text;

pub(super) const NAME: &str = "like";

pub(super) const KIND: Kind = Kind {
    name: NAME,
    needs: Needs::EditOrSync,
    triggers: include_str!("like_triggers.sql"),
    live: "SELECT provider || ':' || id AS key, liked_at AS stamp FROM liked",
    to_wire,
    to_local,
    read,
    valid: |v| parse(v).is_some(),
    exists,
    write,
    remove,
    backup,
    restore,
};

const MAX_TITLE: usize = 256;
const MAX_ARTISTS: usize = 8;
const MAX_ARTIST: usize = 128;
const MAX_DURATION_MS: u64 = 24 * 3_600_000;

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
struct LikeValue {
    title: String,
    #[serde(default)]
    artists: Vec<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    album: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    duration_ms: Option<u64>,
    liked_at: i64,
}

fn text(s: &str, max: usize) -> String {
    safe_text(s, max).trim().to_string()
}

/// Gelen değer: biçimi yanlışsa `None`, uzun metinler kısaltılır.
fn parse(v: &Value) -> Option<LikeValue> {
    let v: LikeValue = Deserialize::deserialize(v).ok()?;
    if v.liked_at < 0 || v.artists.len() > 64 {
        return None;
    }
    Some(LikeValue {
        title: text(&v.title, MAX_TITLE),
        artists: v
            .artists
            .iter()
            .map(|a| text(a, MAX_ARTIST))
            .filter(|a| !a.is_empty())
            .take(MAX_ARTISTS)
            .collect(),
        album: v
            .album
            .map(|a| text(&a, MAX_TITLE))
            .filter(|a| !a.is_empty()),
        duration_ms: v.duration_ms.filter(|d| *d <= MAX_DURATION_MS),
        liked_at: v.liked_at,
    })
}

fn to_wire(ctx: &Ctx<'_>, key: &str) -> Option<String> {
    let (provider, id) = key.split_once(':')?;
    if provider == "ytmusic" {
        return (ctx.env.valid_video_id)(id).then(|| format!("yt:{id}"));
    }
    match &ctx.role {
        Role::Hub { host } if provider == LOCAL_PROVIDER && is_uuid_like(id) => {
            Some(format!("file:{host}:{id}"))
        }
        Role::Client { host } if provider == LAN_PROVIDER => {
            let (h, file) = split_lan_track_id(id)?;
            (h == host).then(|| format!("file:{host}:{file}"))
        }
        _ => None,
    }
}

fn to_local(ctx: &Ctx<'_>, key: &str) -> Option<String> {
    let (space, rest) = key.split_once(':')?;
    match space {
        "yt" if (ctx.env.valid_video_id)(rest) => Some(format!("ytmusic:{rest}")),
        "file" => {
            let (h, file) = rest.split_once(':')?;
            if !is_uuid_like(file) {
                return None;
            }
            match &ctx.role {
                Role::Hub { host } if h == host => Some(format!("{LOCAL_PROVIDER}:{file}")),
                Role::Client { host } if h == host => {
                    Some(format!("{LAN_PROVIDER}:{}", lan_track_id(host, file)))
                }
                _ => None,
            }
        }
        _ => None,
    }
}

fn row_of(conn: &Connection, key: &str) -> anyhow::Result<Option<(String, i64)>> {
    let Some((provider, id)) = key.split_once(':') else {
        return Ok(None);
    };
    Ok(conn
        .prepare_cached("SELECT json, liked_at FROM liked WHERE provider = ?1 AND id = ?2")?
        .query_row(params![provider, id], |r| Ok((r.get(0)?, r.get(1)?)))
        .optional()?)
}

fn exists(conn: &Connection, key: &str) -> anyhow::Result<bool> {
    let Some((provider, id)) = key.split_once(':') else {
        return Ok(false);
    };
    Ok(conn
        .prepare_cached("SELECT EXISTS (SELECT 1 FROM liked WHERE provider = ?1 AND id = ?2)")?
        .query_row([provider, id], |r| r.get(0))?)
}

fn read(conn: &Connection, ctx: &Ctx<'_>, key: &str) -> anyhow::Result<Read> {
    let Some((json, liked_at)) = row_of(conn, key)? else {
        return Ok(Read::Gone);
    };
    // Paylaşılmayan bir bilgisayar dosyasının adı da gitmez.
    if matches!(ctx.role, Role::Hub { .. })
        && let Some(id) = key.strip_prefix("local:")
        && crate::lan::published_track_in(conn, id)?.is_none()
    {
        return Ok(Read::Private);
    }
    let Ok(t) = serde_json::from_str::<Track>(&json) else {
        return Ok(Read::Private);
    };
    let value = LikeValue {
        title: text(&t.title, MAX_TITLE),
        artists: t
            .artists
            .iter()
            .take(MAX_ARTISTS)
            .map(|a| text(&a.name, MAX_ARTIST))
            .collect(),
        album: t.album.map(|a| text(&a.name, MAX_TITLE)),
        duration_ms: t.duration_ms,
        liked_at: liked_at.max(0),
    };
    Ok(Read::Value(serde_json::to_value(value)?))
}

/// Kaydın bu cihazdaki şarkısı. Kapak ve adres hiçbir zaman eşten alınmaz.
fn track_of(
    tx: &Connection,
    ctx: &Ctx<'_>,
    provider: &str,
    id: &str,
    v: &LikeValue,
) -> anyhow::Result<Option<Track>> {
    match &ctx.role {
        Role::Hub { .. } if provider == LOCAL_PROVIDER => {
            return Ok(crate::lan::published_track_in(tx, id)?.map(|r| r.to_track()));
        }
        Role::Client { host } if provider == LAN_PROVIDER => {
            if let Some((_, file)) = split_lan_track_id(id)
                && let Some(t) = crate::lan::mirror_track_in(tx, host, file)?
            {
                return Ok(Some(t.to_track(host)));
            }
        }
        _ => {}
    }
    Ok(Some(Track {
        provider: provider.to_string(),
        id: id.to_string(),
        title: if v.title.is_empty() {
            id.to_string()
        } else {
            v.title.clone()
        },
        artists: v
            .artists
            .iter()
            .map(|name| ArtistRef {
                id: None,
                name: name.clone(),
            })
            .collect(),
        album: v.album.as_ref().map(|name| AlbumRef {
            id: String::new(),
            name: name.clone(),
        }),
        duration_ms: v.duration_ms,
        thumbnails: if provider == "ytmusic" {
            (ctx.env.video_thumbnails)(id)
        } else {
            Vec::new()
        },
        explicit: false,
        view_count: None,
    }))
}

fn write(tx: &Transaction<'_>, ctx: &Ctx<'_>, key: &str, value: &Value) -> anyhow::Result<Written> {
    let (Some((provider, id)), Some(v)) = (key.split_once(':'), parse(value)) else {
        return Ok(Written::Held);
    };
    let liked_at = v.liked_at.min(ctx.now);
    if let Some((_, mine)) = row_of(tx, key)? {
        if liked_at < mine {
            tx.execute(
                "UPDATE liked SET liked_at = ?3 WHERE provider = ?1 AND id = ?2",
                params![provider, id, liked_at],
            )?;
        }
        return Ok(if mine.min(liked_at) < v.liked_at {
            Written::Kept
        } else if liked_at < mine {
            Written::Better
        } else {
            Written::Exact
        });
    }
    let n = match ctx.counts.likes.get() {
        Some(n) => n,
        None => tx.query_row("SELECT COUNT(*) FROM liked", [], |r| r.get(0))?,
    };
    ctx.counts.likes.set(Some(n));
    if n >= i64::try_from(crate::Store::MAX_MIRROR_LIKES)? {
        return Ok(Written::Full);
    }
    let Some(track) = track_of(tx, ctx, provider, id, &v)? else {
        return Ok(Written::Held);
    };
    crate::library::like_in(tx, &track, liked_at)?;
    ctx.counts.likes.set(Some(n + 1));
    tx.prepare_cached("DELETE FROM auto_download_skipped WHERE provider = ?1 AND track_id = ?2")?
        .execute(params![provider, id])?;
    // Saatten ileri bir zaman kısıldıysa eş de bunu öğrenir; yoksa sıralar ayrı kalırdı.
    Ok(if liked_at < v.liked_at {
        Written::Kept
    } else {
        Written::Exact
    })
}

fn remove(tx: &Transaction<'_>, key: &str) -> anyhow::Result<()> {
    if let Some((provider, id)) = key.split_once(':') {
        crate::library::unlike_in(tx, provider, id)?;
    }
    Ok(())
}

#[derive(Serialize, Deserialize)]
struct Backup {
    json: String,
    liked_at: i64,
}

fn backup(conn: &Connection, key: &str) -> anyhow::Result<Option<String>> {
    Ok(match row_of(conn, key)? {
        Some((json, liked_at)) => Some(serde_json::to_string(&Backup { json, liked_at })?),
        None => None,
    })
}

fn restore(tx: &Transaction<'_>, _key: &str, saved: &str) -> anyhow::Result<bool> {
    let b: Backup = serde_json::from_str(saved)?;
    let track: Track = serde_json::from_str(&b.json)?;
    crate::library::like_in(tx, &track, b.liked_at)
}
