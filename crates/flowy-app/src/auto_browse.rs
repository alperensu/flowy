//! Android Auto göz atma ağacı (platformdan bağımsız, test edilebilir).
//!
//! Kotlin `MediaLibraryService` ağacı buradan alır: kök → Son çalınanlar, Beğenilenler,
//! İndirilenler, Listeler (→ her liste). Kitaplık görünümü telefonla aynıdır: Beğenilenler
//! bilgisayarların beğenileriyle birleşiktir, bilgisayara taşınmış yerel listeler yerelde
//! gizlidir ve bilgisayardaki (ayna) listeler ayrıca gösterilir. Bir şarkı seçilince o klasörün listesi o şarkıdan
//! başlayarak aynı çekirdekte çalar; ikinci bir kuyruk ya da çalar yoktur.
//!
//! Medya kimlikleri araçtan (güvenilmeyen bir denetleyiciden) geri gelir: burada katı biçimde
//! ayrıştırılır (bilinen klasörler, sınırlı sıra, sağlayıcı + kimlik biçimi) ve çalmadan önce
//! şarkı depodan yeniden okunur; kimlikteki şarkı o sırada değilse listede aranır, yoksa
//! hiçbir şey çalmaz. Kapak olarak yalnız `https` adresi verilir (yerel dosya yolu dışarı
//! çıkmaz).

use std::sync::Mutex;

use flowy_core::{AppCommand, QueueSource};
use flowy_plugin_api::Track;
use flowy_store::Store;
use serde::Serialize;

pub const ROOT: &str = "root";
/// Bir klasörde en çok bu kadar öğe gösterilir (araç ekranı için zaten fazlası).
pub const MAX_CHILDREN: usize = 200;
const MAX_ID_LEN: usize = 256;
/// `browse` yanıtı: çekirdek çalışmıyor (depo yok). Kotlin bunu sürücüye "Flowy'yi telefonda
/// bir kez aç" satırı olarak gösterir; `MediaBridge.BROWSE_OFFLINE` ile aynı olmalı.
pub const OFFLINE: &str = "{\"offline\":true}";

/// Ağaçtaki klasörler.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Folder {
    Recent,
    Liked,
    Downloads,
    Playlists,
    Playlist(i64),
    /// Bağlı bilgisayarın listesi (telefondaki ayna): `lan:<bilgisayar>:<liste>`.
    Mirror {
        host: String,
        list: String,
    },
}

impl Folder {
    fn id(&self) -> String {
        match self {
            Self::Recent => "recent".into(),
            Self::Liked => "liked".into(),
            Self::Downloads => "downloads".into(),
            Self::Playlists => "playlists".into(),
            Self::Playlist(n) => format!("pl:{n}"),
            Self::Mirror { host, list } => format!("lan:{host}:{list}"),
        }
    }

    /// Katı ayrıştırma: yalnız bilinen adlar ve pozitif bir liste numarası.
    pub fn parse(s: &str) -> Option<Self> {
        Some(match s {
            "recent" => Self::Recent,
            "liked" => Self::Liked,
            "downloads" => Self::Downloads,
            "playlists" => Self::Playlists,
            _ if s.starts_with("lan:") => {
                let (host, list) = s.strip_prefix("lan:")?.split_once(':')?;
                if !flowy_store::is_uuid_like(host) || !flowy_store::is_lan_list_id(list) {
                    return None;
                }
                Self::Mirror {
                    host: host.to_string(),
                    list: list.to_string(),
                }
            }
            _ => {
                let n = s.strip_prefix("pl:")?;
                if n.is_empty() || n.len() > 18 || !n.bytes().all(|b| b.is_ascii_digit()) {
                    return None;
                }
                let n: i64 = n.parse().ok()?;
                if n <= 0 {
                    return None;
                }
                Self::Playlist(n)
            }
        })
    }
}

/// Bir şarkı öğesi: `<klasör>|<sıra>|<sağlayıcı>:<kimlik>`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Item {
    pub folder: Folder,
    pub index: usize,
    pub provider: String,
    pub id: String,
}

impl Item {
    pub fn media_id(&self) -> String {
        format!(
            "{}|{}|{}:{}",
            self.folder.id(),
            self.index,
            self.provider,
            self.id
        )
    }

    pub fn parse(s: &str) -> Option<Self> {
        if s.len() > MAX_ID_LEN {
            return None;
        }
        let mut parts = s.split('|');
        let folder = Folder::parse(parts.next()?)?;
        if folder == Folder::Playlists {
            return None;
        }
        let index = parts.next()?;
        if index.is_empty() || index.len() > 4 || !index.bytes().all(|b| b.is_ascii_digit()) {
            return None;
        }
        let index: usize = index.parse().ok()?;
        if index >= MAX_CHILDREN {
            return None;
        }
        let (provider, id) = parts.next()?.split_once(':')?;
        if parts.next().is_some() || !flowy_lan::handoff::handoff_ident_ok(provider, id) {
            return None;
        }
        Some(Self {
            folder,
            index,
            provider: provider.to_string(),
            id: id.to_string(),
        })
    }
}

/// Kotlin'e giden bir düğüm.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct Node {
    pub id: String,
    pub title: String,
    pub subtitle: String,
    /// Yalnız `https` kapak adresi; yoksa boş.
    pub art: String,
    pub playable: bool,
}

fn https_art(t: &Track) -> String {
    t.thumbnails
        .iter()
        .filter(|th| th.url.starts_with("https://"))
        .filter(|th| th.width == 0 || th.width <= 800)
        .max_by_key(|th| th.width)
        .or_else(|| {
            t.thumbnails
                .iter()
                .find(|th| th.url.starts_with("https://"))
        })
        .map(|th| th.url.clone())
        .unwrap_or_default()
}

fn artists(t: &Track) -> String {
    t.artists
        .iter()
        .map(|a| a.name.as_str())
        .collect::<Vec<_>>()
        .join(", ")
}

fn text(s: &str, max: usize) -> String {
    flowy_store::safe_text(s, max).trim().to_string()
}

/// Bir klasörün şarkıları (en çok [`MAX_CHILDREN`]), ağaçta görünen sırayla.
pub fn folder_tracks(store: &Store, folder: &Folder) -> Vec<Track> {
    let mut tracks = match folder {
        Folder::Recent => {
            // Aynı şarkı art arda çalındıysa bir kez görünür.
            let mut seen = std::collections::HashSet::new();
            store
                .recent_plays(MAX_CHILDREN * 2)
                .unwrap_or_default()
                .into_iter()
                .map(|(t, _)| t)
                .filter(|t| seen.insert(flowy_core::track_key(t)))
                .collect()
        }
        // Telefonla aynı görünüm: yerel beğeniler + bilgisayarların beğenileri.
        Folder::Liked => crate::pages::library::liked_merged(store).unwrap_or_default(),
        Folder::Downloads => store.downloaded_tracks().unwrap_or_default(),
        Folder::Playlist(id) => store.playlist_tracks(*id).unwrap_or_default(),
        Folder::Mirror { host, list } => store
            .lan_mirror_playlist_entries_head(host, list, MAX_CHILDREN * 2)
            .ok()
            .and_then(|jsons| {
                flowy_lan::mirror_entries_to_tracks(store, host, &jsons, MAX_CHILDREN).ok()
            })
            .unwrap_or_default(),
        Folder::Playlists => Vec::new(),
    };
    tracks.retain(|t| flowy_lan::handoff::handoff_ident_ok(&t.provider, &t.id));
    tracks.truncate(MAX_CHILDREN);
    tracks
}

/// Bir üst düğümün çocukları; bilinmeyen kimlik `None`.
pub fn children(store: &Store, parent: &str) -> Option<Vec<Node>> {
    use crate::i18n::t;
    if parent == ROOT {
        let folder = |f: Folder, title: &str| Node {
            id: f.id(),
            title: title.to_string(),
            subtitle: String::new(),
            art: String::new(),
            playable: false,
        };
        return Some(vec![
            folder(Folder::Recent, t("Son çalınanlar")),
            folder(Folder::Liked, t("Beğenilenler")),
            folder(Folder::Downloads, t("İndirilenler")),
            folder(Folder::Playlists, t("Listeler")),
        ]);
    }
    let folder = Folder::parse(parent)?;
    if folder == Folder::Playlists {
        let mut nodes: Vec<Node> = store
            .playlists()
            .unwrap_or_default()
            .into_iter()
            .take(MAX_CHILDREN)
            .map(|p| Node {
                id: Folder::Playlist(p.id).id(),
                title: text(&p.name, 100),
                subtitle: crate::i18n::tn("{n} şarkı", p.track_count as usize),
                art: store
                    .playlist_head(p.id, 1)
                    .ok()
                    .and_then(|h| h.first().map(https_art))
                    .unwrap_or_default(),
                playable: false,
            })
            .collect();
        // Bilgisayardaki listeler (telefonun kitaplığındaki gibi, bilgisayar etiketiyle).
        'hosts: for host in store.lan_hosts().unwrap_or_default() {
            if nodes.len() >= MAX_CHILDREN {
                break;
            }
            // Bekleyen ekleme/çıkarma olan listeler tam okunmaz (araç üye sayısını göstermez).
            let (all_lists, edited) = store
                .lan_effective_playlists_uncounted(&host.host_id)
                .unwrap_or_default();
            let lists: Vec<_> = all_lists
                .into_iter()
                .filter(|l| flowy_store::is_lan_list_id(&l.playlist_id))
                .take(MAX_CHILDREN - nodes.len())
                .collect();
            if lists.is_empty() {
                continue;
            }
            // Kapaklar: bekleyen işlemler cihaz başına bir kez okunur, her listeden yalnız ilk
            // satır alınır.
            let ids: Vec<String> = lists.iter().map(|l| l.playlist_id.clone()).collect();
            let heads = store
                .lan_mirror_playlist_heads(&host.host_id, &ids, 1)
                .unwrap_or_default();
            for l in lists {
                if nodes.len() >= MAX_CHILDREN {
                    break 'hosts;
                }
                let f = Folder::Mirror {
                    host: host.host_id.clone(),
                    list: l.playlist_id.clone(),
                };
                if Folder::parse(&f.id()).as_ref() != Some(&f) {
                    continue;
                }
                let art = heads
                    .get(&l.playlist_id)
                    .and_then(|j| {
                        flowy_lan::mirror_entries_to_tracks(store, &host.host_id, j, 1).ok()
                    })
                    .and_then(|h| h.first().map(https_art))
                    .unwrap_or_default();
                nodes.push(Node {
                    id: f.id(),
                    title: text(&l.name, 100),
                    subtitle: text(
                        &if edited.contains(&l.playlist_id) {
                            text(&host.label, 48)
                        } else {
                            format!(
                                "{} · {}",
                                text(&host.label, 48),
                                crate::i18n::tn("{n} şarkı", l.track_count as usize)
                            )
                        },
                        200,
                    ),
                    art,
                    playable: false,
                });
            }
        }
        return Some(nodes);
    }
    Some(
        folder_tracks(store, &folder)
            .iter()
            .enumerate()
            .map(|(i, t)| Node {
                id: Item {
                    folder: folder.clone(),
                    index: i,
                    provider: t.provider.clone(),
                    id: t.id.clone(),
                }
                .media_id(),
                title: text(&t.title, 200),
                subtitle: text(&artists(t), 200),
                art: https_art(t),
                playable: true,
            })
            .collect(),
    )
}

/// Çocukların JSON hâli (Kotlin bunu `MediaItem`'lara çevirir).
pub fn nodes_json(nodes: &[Node]) -> String {
    serde_json::to_string(nodes).unwrap_or_else(|_| "[]".into())
}

/// Seçilen öğenin çalınacak bağlamı: klasör listesi ve başlangıç sırası. Kimlikteki şarkı o
/// sırada değilse (liste o arada değişti) listede aranır; bulunamazsa `None`.
pub fn resolve_play(store: &Store, media_id: &str) -> Option<(Vec<Track>, usize, QueueSource)> {
    let item = Item::parse(media_id)?;
    let tracks = folder_tracks(store, &item.folder);
    let matches = |t: &Track| t.provider == item.provider && t.id == item.id;
    let start = if tracks.get(item.index).is_some_and(matches) {
        item.index
    } else {
        tracks.iter().position(matches)?
    };
    let source = match &item.folder {
        Folder::Recent => QueueSource::History,
        Folder::Liked => QueueSource::Liked,
        Folder::Downloads => QueueSource::Single,
        Folder::Playlist(n) => QueueSource::Playlist(format!("local:{n}")),
        Folder::Mirror { .. } => QueueSource::Single,
        Folder::Playlists => return None,
    };
    Some((tracks, start, source))
}

static STORE: Mutex<Option<Store>> = Mutex::new(None);

/// Çekirdeğin deposu (Android girişi çekirdek kurulunca verir, kapanınca alır).
pub fn set_store(store: Option<Store>) {
    *STORE.lock().unwrap_or_else(|e| e.into_inner()) = store;
}

fn store() -> Option<Store> {
    STORE.lock().unwrap_or_else(|e| e.into_inner()).clone()
}

/// Kotlin `onGetChildren`: çekirdek yoksa `None` (araç "kullanılamıyor" gösterir).
pub fn browse(parent: &str) -> Option<String> {
    if parent.len() > MAX_ID_LEN {
        return None;
    }
    let Some(store) = store() else {
        return Some(OFFLINE.to_string());
    };
    // Ağaç bir kez kurulur: bilinmeyen kimlik `None`, başarılı sonuç doğrudan JSON'a çevrilir.
    children(&store, parent).map(|nodes| nodes_json(&nodes))
}

/// Kotlin `onSetMediaItems`: seçilen öğeyi çalar. `true`: çekirdeğe gönderildi.
pub fn play(media_id: &str) -> bool {
    let Some(store) = store() else { return false };
    let Some((tracks, start, source)) = resolve_play(&store, media_id) else {
        return false;
    };
    let cmd = AppCommand::PlayContext {
        tracks,
        start,
        source,
    };
    if crate::listen_together::guest_blocks(&cmd) {
        return false;
    }
    crate::android_media::send(cmd)
}

#[cfg(test)]
mod tests {
    use super::*;
    use flowy_plugin_api::{ArtistRef, Thumbnail};

    const LOCAL: &str = "22222222-2222-4222-8222-222222222222";

    fn yt(id: &str, title: &str) -> Track {
        Track {
            provider: "ytmusic".into(),
            id: id.into(),
            title: title.into(),
            artists: vec![ArtistRef {
                id: None,
                name: "Sanatçı".into(),
            }],
            album: None,
            duration_ms: Some(1000),
            thumbnails: vec![
                Thumbnail {
                    url: "http://insecure/a.jpg".into(),
                    width: 120,
                    height: 120,
                },
                Thumbnail {
                    url: format!("https://i.ytimg.com/vi/{id}/hq.jpg"),
                    width: 480,
                    height: 360,
                },
            ],
            explicit: false,
            view_count: None,
        }
    }

    fn store_with_library() -> (Store, i64) {
        let store = Store::open_in_memory().unwrap();
        store.like(&yt("ytvideo0001", "Beğeni 1")).unwrap();
        store.like(&yt("ytvideo0002", "Beğeni 2")).unwrap();
        store
            .record_play(&yt("ytvideo0003", "Çalınan"), 100)
            .unwrap();
        store
            .record_play(&yt("ytvideo0003", "Çalınan"), 101)
            .unwrap();
        store
            .record_play(&yt("ytvideo0004", "Daha eski"), 50)
            .unwrap();
        let pl = store.create_playlist("Yol listesi", None).unwrap();
        store
            .add_to_playlist(
                pl,
                &[yt("ytvideo0005", "Yol 1"), yt("ytvideo0006", "Yol 2")],
            )
            .unwrap();
        (store, pl)
    }

    #[test]
    fn the_root_has_the_four_folders() {
        let (store, _) = store_with_library();
        let root = children(&store, ROOT).unwrap();
        let ids: Vec<_> = root.iter().map(|n| n.id.as_str()).collect();
        assert_eq!(ids, ["recent", "liked", "downloads", "playlists"]);
        assert!(root.iter().all(|n| !n.playable && !n.title.is_empty()));
    }

    #[test]
    fn folders_hold_the_library_with_safe_art_and_playable_items() {
        let (store, pl) = store_with_library();
        let liked = children(&store, "liked").unwrap();
        assert_eq!(liked.len(), 2);
        assert!(liked.iter().all(|n| n.playable));
        assert!(liked.iter().all(|n| n.art.starts_with("https://")));
        // Recent plays: newest first, a repeated track once.
        let recent = children(&store, "recent").unwrap();
        let titles: Vec<_> = recent.iter().map(|n| n.title.as_str()).collect();
        assert_eq!(titles, ["Çalınan", "Daha eski"]);
        // Nothing downloaded: an empty folder, not an error.
        assert_eq!(children(&store, "downloads").unwrap(), vec![]);
        let lists = children(&store, "playlists").unwrap();
        assert_eq!(lists.len(), 1);
        assert_eq!(lists[0].id, format!("pl:{pl}"));
        assert!(!lists[0].playable);
        let songs = children(&store, &lists[0].id).unwrap();
        assert_eq!(songs.len(), 2);
        assert_eq!(songs[1].title, "Yol 2");
        // The JSON Kotlin reads.
        let json: serde_json::Value =
            serde_json::from_str(&nodes_json(&children(&store, "liked").unwrap())).unwrap();
        assert_eq!(json.as_array().unwrap().len(), 2);
        assert!(json[0].get("playable").is_some());
    }

    const HOST: &str = "11111111-1111-4111-8111-111111111111";

    /// Bilgisayarı aynasıyla kurar: bir beğeni ve `list-1` listesinde bir şarkı.
    fn with_mirror(store: &Store) {
        store
            .lan_host_put(&flowy_store::LanHostRecord {
                host_id: HOST.into(),
                label: "Masaüstü".into(),
                address: "10.0.0.2".into(),
                port: 1,
                fingerprint: String::new(),
                device_id: "dev".into(),
                paired_at: 0,
                active_snapshot: None,
                catalog_revision: 0,
                refreshed_at: None,
                stale: false,
            })
            .unwrap();
        let snap = store.lan_mirror_begin(HOST).unwrap();
        let entry = |id: &str, title: &str| {
            serde_json::json!({
                "kind": "ref", "provider": "ytmusic", "id": id, "title": title,
                "artists": ["A"], "album": null, "duration_ms": null
            })
            .to_string()
        };
        store
            .lan_mirror_put_like(HOST, snap, 0, &entry("ytvideo0010", "PC beğenisi"))
            .unwrap();
        store
            .lan_mirror_put_playlist(
                HOST,
                snap,
                &flowy_store::MirrorPlaylist {
                    playlist_id: "list-1".into(),
                    name: "PC listesi".into(),
                    track_count: 1,
                },
            )
            .unwrap();
        store
            .lan_mirror_put_entry(HOST, snap, "list-1", 0, &entry("ytvideo0011", "PC şarkısı"))
            .unwrap();
        store.lan_mirror_activate(HOST, snap, 1, "dev").unwrap();
    }

    /// L1: araç, telefonla aynı birleşik kitaplığı gösterir ve oynatır.
    #[test]
    fn the_car_sees_the_same_merged_library_as_the_phone() {
        let (store, pl) = store_with_library();
        with_mirror(&store);
        // Beğenilenler: yerel iki + bilgisayarın bir beğenisi.
        let liked = children(&store, "liked").unwrap();
        let titles: Vec<_> = liked.iter().map(|n| n.title.as_str()).collect();
        assert_eq!(liked.len(), 3, "{titles:?}");
        assert!(titles.contains(&"PC beğenisi"));
        // Bilgisayara taşınmış yerel liste yerelde gizlidir, bilgisayardaki liste görünür.
        store.set("lan.migrated_lists", &vec![pl]).unwrap();
        let lists = children(&store, "playlists").unwrap();
        assert_eq!(lists.len(), 1, "{lists:?}");
        assert_eq!(lists[0].id, format!("lan:{HOST}:list-1"));
        assert_eq!(lists[0].title, "PC listesi");
        assert!(lists[0].subtitle.starts_with("Masaüstü"));
        let songs = children(&store, &lists[0].id).unwrap();
        assert_eq!(songs.len(), 1);
        assert_eq!(songs[0].title, "PC şarkısı");
        // Seçilen ayna şarkısı kendi listesinden çalınır; kimlik kısa sınırı aşmaz.
        assert!(songs[0].id.len() < MAX_ID_LEN);
        let (tracks, start, source) = resolve_play(&store, &songs[0].id).unwrap();
        assert_eq!((tracks.len(), start, source), (1, 0, QueueSource::Single));
        // Beğenilen bir bilgisayar şarkısı da çalınır.
        let pc_like = liked.iter().find(|n| n.title == "PC beğenisi").unwrap();
        assert!(resolve_play(&store, &pc_like.id).is_some());
        // Kimlik katı ayrıştırılır.
        for bad in [
            "lan:x:list-1",
            &format!("lan:{HOST}:"),
            &format!("lan:{HOST}:a/b"),
            &format!("lan:{HOST}"),
        ] {
            assert!(Folder::parse(bad).is_none(), "{bad}");
        }
    }

    /// Y8/Y12: kapaklar tek parti okumayla gelir (satır sınırı SQL'de), kimliği hiçbir yüzeyin
    /// yönlendiremediği liste araçta ve telefon kitaplığında görünmez.
    #[test]
    fn mirror_covers_are_one_batch_and_unroutable_lists_are_hidden() {
        let (store, _) = store_with_library();
        with_mirror(&store);
        // İkinci liste: geçersiz kimlik (yol ayırıcılı) ve üç satır.
        let snap = store.lan_mirror_begin(HOST).unwrap();
        let entry = |id: &str| {
            serde_json::json!({
                "kind": "ref", "provider": "ytmusic", "id": id, "title": id,
                "artists": ["A"], "album": null, "duration_ms": null
            })
            .to_string()
        };
        for (pl, name) in [("list-1", "İyi"), ("a/b", "Kötü")] {
            store
                .lan_mirror_put_playlist(
                    HOST,
                    snap,
                    &flowy_store::MirrorPlaylist {
                        playlist_id: pl.into(),
                        name: name.into(),
                        track_count: 3,
                    },
                )
                .unwrap();
            for (i, id) in ["ytvideo0021", "ytvideo0022", "ytvideo0023"]
                .iter()
                .enumerate()
            {
                store
                    .lan_mirror_put_entry(HOST, snap, pl, i as i64, &entry(id))
                    .unwrap();
            }
        }
        store.lan_mirror_activate(HOST, snap, 1, "dev").unwrap();
        let heads = store
            .lan_mirror_playlist_heads(HOST, &["list-1".to_string(), "a/b".to_string()], 1)
            .unwrap();
        assert_eq!(heads["list-1"].len(), 1);
        assert_eq!(heads["a/b"].len(), 1);
        let lists = children(&store, "playlists").unwrap();
        let mirrored: Vec<_> = lists.iter().filter(|n| n.id.starts_with("lan:")).collect();
        assert_eq!(mirrored.len(), 1, "{lists:?}");
        assert_eq!(mirrored[0].title, "İyi");
        // Telefon kitaplığı da aynı doğrulayıcıyı kullanır.
        let entries = crate::pages::library::lan_library_entries(&store);
        assert!(
            entries
                .iter()
                .flat_map(|e| &e.playlists)
                .all(|l| flowy_store::is_lan_list_id(&l.playlist_id))
        );
        assert!(!flowy_store::is_lan_list_id("a/b"));
        assert!(!flowy_store::is_lan_list_id(&"x".repeat(65)));
        assert!(flowy_store::is_lan_list_id("list-1_A"));
    }

    /// L2: `browse` ağacı bir kez kurar; bilinmeyen kimlik `None` kalır.
    #[test]
    fn the_tree_is_built_once_for_the_json() {
        let (store, _) = store_with_library();
        let nodes = children(&store, "liked").unwrap();
        let json = nodes_json(&nodes);
        let back: Vec<serde_json::Value> = serde_json::from_str(&json).unwrap();
        assert_eq!(back.len(), nodes.len());
        assert!(children(&store, "settings").is_none());
    }

    #[test]
    fn a_picked_item_plays_its_folder_from_that_track() {
        let (store, pl) = store_with_library();
        let songs = children(&store, &format!("pl:{pl}")).unwrap();
        let (tracks, start, source) = resolve_play(&store, &songs[1].id).unwrap();
        assert_eq!(tracks.len(), 2);
        assert_eq!(tracks[start].title, "Yol 2");
        assert_eq!(source, QueueSource::Playlist(format!("local:{pl}")));
        // The list changed meanwhile: the track is found by its id.
        store
            .add_to_playlist(pl, &[yt("ytvideo0007", "Yeni")])
            .unwrap();
        let moved = Item {
            folder: Folder::Playlist(pl),
            index: 0,
            provider: "ytmusic".into(),
            id: "ytvideo0006".into(),
        };
        let (tracks, start, _) = resolve_play(&store, &moved.media_id()).unwrap();
        assert_eq!(tracks[start].id, "ytvideo0006");
        // A track no longer in the folder plays nothing.
        let gone = Item {
            id: "ytvideo0009".into(),
            ..moved
        };
        assert!(resolve_play(&store, &gone.media_id()).is_none());
    }

    #[test]
    fn media_ids_from_the_car_are_parsed_strictly() {
        let ok = format!("liked|3|local:{LOCAL}");
        assert!(Item::parse(&ok).is_some());
        assert!(Item::parse("pl:12|0|ytmusic:ytvideo0001").is_some());
        for bad in [
            "",
            "root",
            "liked",
            "liked|3",
            "liked|-1|ytmusic:ytvideo0001",
            "liked|99999|ytmusic:ytvideo0001",
            "liked|200|ytmusic:ytvideo0001",
            "liked|1|ytmusic:../../etc",
            "liked|1|file:/sdcard/a.mp3",
            "liked|1|ytmusic:ytvideo0001|x",
            "playlists|0|ytmusic:ytvideo0001",
            "pl:0|0|ytmusic:ytvideo0001",
            "pl:-3|0|ytmusic:ytvideo0001",
            "pl:abc|0|ytmusic:ytvideo0001",
            "other|0|ytmusic:ytvideo0001",
        ] {
            assert!(Item::parse(bad).is_none(), "{bad}");
        }
        assert!(Item::parse(&format!("liked|1|ytmusic:{}", "a".repeat(200))).is_none());
        assert!(Folder::parse("pl:99999999999999999999").is_none());
        // An unknown parent has no children.
        let (store, _) = store_with_library();
        assert!(children(&store, "settings").is_none());
        assert!(children(&store, "pl:x").is_none());
    }

    #[test]
    fn without_a_running_core_the_car_is_told_to_open_flowy() {
        // Testler genel depoyu hiç kurmaz: çekirdek kapalı sayılır.
        assert_eq!(browse(ROOT).as_deref(), Some(OFFLINE));
        assert!(!play("liked|0|ytmusic:ytvideo0001"));
        // Çok uzun kimlik depoya bakılmadan reddedilir.
        assert!(browse(&"a".repeat(MAX_ID_LEN + 1)).is_none());
    }
}
