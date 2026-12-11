//! Ana sayfa rafları.

use flowy_plugin_api::{HomeShelf, Track};

use super::{media_card, track_card};
use crate::CardItem;

/// Raf başına en çok bu kadar kart (yatay kaydırma, bellek sınırı).
pub const SHELF_LIMIT: usize = 20;

/// Bir rafın görünüm modeli (başlık + kartlar).
#[derive(Debug, Clone)]
pub struct ShelfVm {
    pub title: String,
    pub items: Vec<CardItem>,
}

/// Yerel "Son çalınanlar" rafı (geçmiş varsa) + sağlayıcı rafları. Boş raflar atlanır.
pub fn home_shelves(recent: &[Track], remote: &[HomeShelf]) -> Vec<ShelfVm> {
    let mut out = Vec::new();
    if !recent.is_empty() {
        out.push(ShelfVm {
            title: "Son çalınanlar".into(),
            items: recent.iter().take(SHELF_LIMIT).map(track_card).collect(),
        });
    }
    for s in remote {
        let items: Vec<CardItem> = s.items.iter().take(SHELF_LIMIT).map(media_card).collect();
        if !items.is_empty() && !s.title.trim().is_empty() {
            out.push(ShelfVm {
                title: s.title.clone(),
                items,
            });
        }
    }
    out
}

/// Geçmişte aynı şarkı birden çok kez olabilir: ilk görüleni tut.
pub fn dedup_recent(plays: Vec<Track>) -> Vec<Track> {
    let mut seen = std::collections::HashSet::new();
    plays
        .into_iter()
        .filter(|t| seen.insert(flowy_core::track_key(t)))
        .collect()
}
