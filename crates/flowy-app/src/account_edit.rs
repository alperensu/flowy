//! Telefondan ortak hesabı (bilgisayar) düzenleme: beğeni, listeye ekleme ve listeden çıkarma.
//!
//! Telefon ortak hesap bilgisayarının (`account_home`) aynasını gösterir; değişiklikler önce
//! kalıcı giden kutusuna yazılır (ekranda hemen görünür), sonra `lan_live` döngüsü bilgisayara
//! yollar. Bu modül yalnız karar ve dönüşüm yapar; ağ işi `flowy_lan` alıcısındadır.

use flowy_plugin_api::Track;
use flowy_store::{
    EnqueueError, LibraryOp, OpEntryAdd, OpTrack, OpTrackKey, OutboxSummary, Store,
    split_lan_track_id,
};

use crate::i18n::{t, tf};

/// Bir beğeni dokunuşunun nereye gideceği.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum LikeRoute {
    /// Eski yol: telefonun kendi beğenisi (ortak hesap yok ya da şarkı hesaba yazılamaz).
    Local,
    /// Yalnız hesaba yazıldı; telefonda ayrıca bir şey yapılmaz.
    Account,
    /// Hesaba yazıldı VE telefonun kendi beğenisi de kaldırılmalı (çift beğeni kaldırma).
    AccountAndLocal,
    /// Yazılamadı; kullanıcıya mesaj gösterildi.
    Refused,
}

/// Ortak hesap bilgisayarının kimliği (varsa).
pub fn home_host(store: &Store) -> Option<String> {
    store.lan_account_home().ok().flatten()
}

fn clip(s: &str, max: usize) -> String {
    flowy_store::safe_text(s, max)
}

/// Şarkıyı hesaba yazılabilir biçime çevirir. YouTube Music şarkıları geçerli kimlikle,
/// bilgisayarın kendi dosyaları (`lan`) yalnız AYNI bilgisayardan geliyorsa kabul edilir;
/// telefonun yerel dosyaları hesaba yazılamaz.
pub fn op_track(home: &str, t: &Track) -> Option<OpTrack> {
    if t.provider == flowy_ytmusic::PROVIDER_ID {
        if !flowy_ytmusic::is_valid_video_id(&t.id) {
            return None;
        }
        return Some(OpTrack::Ytmusic {
            id: t.id.clone(),
            title: clip(&t.title, 200),
            artists: t.artists.iter().map(|a| clip(&a.name, 120)).collect(),
            album: t.album.as_ref().map(|a| clip(&a.name, 200)),
            duration_ms: t.duration_ms,
        });
    }
    if t.provider == flowy_store::LAN_PROVIDER {
        let (host, track) = split_lan_track_id(&t.id)?;
        if host == home {
            return Some(OpTrack::HostLocal {
                track_id: track.to_string(),
            });
        }
    }
    None
}

fn op_key(home: &str, t: &Track) -> Option<OpTrackKey> {
    op_track(home, t).map(|o| o.key())
}

/// Gösterilecek hata metni.
fn enqueue_message(e: &EnqueueError) -> String {
    match e {
        EnqueueError::Full => t("Bekleyen değişiklik çok fazla; bilgisayara bağlanınca devam eder"),
        EnqueueError::TooLarge => t("Bu değişiklik çok büyük"),
        EnqueueError::NotAccountHome => t("Bu bilgisayar ortak hesap değil"),
    }
    .to_string()
}

/// Bir kalp dokunuşunu yönlendirir. `local` telefonun kendi beğenisi, `mirror` hesabın (etkin
/// görünümün) beğenisidir. İleti gerekiyorsa ikinci değerde döner.
pub fn route_like(
    store: &Store,
    track: &Track,
    local: bool,
    mirror: bool,
) -> (LikeRoute, Option<String>) {
    let Some(home) = home_host(store) else {
        return (LikeRoute::Local, None);
    };
    let Some(op) = op_track(&home, track) else {
        // Hesaba yazılamayan şarkı: telefonun kendi beğenisi. Yalnız hesapta beğenilmişse
        // (başka kaynaktan) kaldırma yolu yoktur.
        return (LikeRoute::Local, None);
    };
    // `mirror` is the union over every connected computer; only the account home's own like
    // can be removed through the outbox. A like that comes from another computer only keeps the
    // old "it comes from the computer" notice (the caller handles `Local`).
    let key = op.key();
    let in_home = mirror
        && store
            .lan_effective_likes(&home, usize::MAX)
            .unwrap_or_default()
            .iter()
            .any(|j| entry_key(j).as_ref() == Some(&key));
    if mirror && !in_home && !local {
        return (LikeRoute::Local, None);
    }
    let hearted = local || mirror;
    let ops = if hearted {
        if in_home {
            vec![LibraryOp::LikeUnset { track: op.key() }]
        } else {
            Vec::new()
        }
    } else {
        vec![LibraryOp::LikeSet { track: op }]
    };
    if !ops.is_empty() {
        match store.lan_outbox_enqueue(&home, ops) {
            Ok(Ok(_)) => crate::lan_live::kick(),
            Ok(Err(e)) => return (LikeRoute::Refused, Some(enqueue_message(&e))),
            Err(e) => {
                crate::warn(format!("değişiklik kuyruğa yazılamadı: {e:#}"));
                return (
                    LikeRoute::Refused,
                    Some(t("Değişiklik kaydedilemedi").to_string()),
                );
            }
        }
    }
    match (hearted, local) {
        (true, true) => (LikeRoute::AccountAndLocal, None),
        _ => (LikeRoute::Account, None),
    }
}

/// Hesap listelerine eklemek için seçilebilecek listeler (`(kimlik, ad)`), ad sırasıyla.
pub fn account_playlists(store: &Store) -> Vec<(String, String)> {
    let Some(home) = home_host(store) else {
        return Vec::new();
    };
    let mut lists: Vec<(String, String)> = store
        .lan_mirror_playlists(&home)
        .unwrap_or_default()
        .into_iter()
        .map(|p| (p.playlist_id, p.name))
        .collect();
    lists.sort_by_key(|(_, n)| n.to_lowercase());
    lists
}

/// `tracks` şarkılarını hesabın `playlist_id` listesinin sonuna ekler. Hesaba yazılamayan
/// (telefonun yerel dosyası) şarkılar atlanır; kaç tanesi eklendiği döner.
pub fn add_to_playlist(
    store: &Store,
    playlist_id: &str,
    tracks: &[Track],
) -> Result<usize, String> {
    let home = home_host(store).ok_or_else(|| t("Ortak hesap bağlı değil").to_string())?;
    let mut items = Vec::new();
    for tr in tracks {
        if let Some(op) = op_track(&home, tr) {
            items.push(OpEntryAdd {
                entry_uid: uuid::Uuid::new_v4().to_string(),
                track: op,
            });
        }
    }
    if items.is_empty() {
        return Err(t("Bu şarkı bilgisayardaki listeye eklenemez").to_string());
    }
    let n = items.len();
    // Büyük eklemeler 25'lik işlemlere bölünür (tek işlem boyut sınırı).
    let ops: Vec<LibraryOp> = items
        .chunks(25)
        .map(|c| LibraryOp::EntriesAdd {
            playlist_id: playlist_id.to_string(),
            items: c.to_vec(),
            anchor: Default::default(),
        })
        .collect();
    match store.lan_outbox_enqueue(&home, ops) {
        Ok(Ok(_)) => {
            crate::lan_live::kick();
            Ok(n)
        }
        Ok(Err(e)) => Err(enqueue_message(&e)),
        Err(e) => {
            crate::warn(format!("değişiklik kuyruğa yazılamadı: {e:#}"));
            Err(t("Değişiklik kaydedilemedi").to_string())
        }
    }
}

/// Hesap listesinde `track` şarkısının dokunulan satırını çıkarır. `occurrence`, aynı şarkının
/// görünen listede bu satırdan önce kaç kez geçtiğidir: aynı şarkı iki kez varsa dokunulan
/// satır gider, ilki değil. Satır kimliği etkin görünümden bulunur.
pub fn remove_from_playlist(
    store: &Store,
    playlist_id: &str,
    track: &Track,
    occurrence: usize,
) -> Result<(), String> {
    let home = home_host(store).ok_or_else(|| t("Ortak hesap bağlı değil").to_string())?;
    let key = op_key(&home, track)
        .ok_or_else(|| t("Bu şarkı bilgisayardaki listeden çıkarılamaz").to_string())?;
    let entries = store
        .lan_mirror_playlist_entries_effective(&home, playlist_id)
        .map_err(|e| format!("{e:#}"))?;
    let uid = entries
        .iter()
        .filter(|e| entry_key(&e.json).as_ref() == Some(&key))
        .nth(occurrence)
        .and_then(|e| e.uid.clone())
        .ok_or_else(|| t("Satır bulunamadı; liste yenileniyor").to_string())?;
    let op = LibraryOp::EntryRemove {
        playlist_id: playlist_id.to_string(),
        entry_uid: uid,
        track_hint: Some(key),
    };
    match store.lan_outbox_enqueue(&home, vec![op]) {
        Ok(Ok(_)) => {
            crate::lan_live::kick();
            Ok(())
        }
        Ok(Err(e)) => Err(enqueue_message(&e)),
        Err(e) => {
            crate::warn(format!("değişiklik kuyruğa yazılamadı: {e:#}"));
            Err(t("Değişiklik kaydedilemedi").to_string())
        }
    }
}

/// Bilgisayar liste oluşturma/ad değiştirme/silme/taşıma işlemlerini biliyor mu (`hello.caps`)?
/// Eski bir bilgisayar bunları tanımaz; o zaman bu işlemler hiç sunulmaz.
pub fn playlists_supported(store: &Store, host_id: &str) -> bool {
    store
        .lan_host_caps(host_id)
        .iter()
        .any(|c| c == flowy_lan::wire::CAP_LIBRARY_PLAYLISTS)
}

/// Bilgisayar yerel kitaplığın hesaba taşınmasını (`likes_import`) biliyor mu?
pub fn likes_import_supported(store: &Store, host_id: &str) -> bool {
    store
        .lan_host_caps(host_id)
        .iter()
        .any(|c| c == flowy_lan::wire::CAP_LIBRARY_LIKES_IMPORT)
}

fn enqueue_one(store: &Store, op: LibraryOp, delay_secs: i64) -> Result<String, String> {
    let home = home_host(store).ok_or_else(|| t("Ortak hesap bağlı değil").to_string())?;
    if !playlists_supported(store, &home) {
        return Err(
            t("Bilgisayardaki Flowy bu işlemi henüz desteklemiyor; bilgisayarı güncelle")
                .to_string(),
        );
    }
    match store.lan_outbox_enqueue_after(&home, vec![op], delay_secs) {
        Ok(Ok(ids)) => {
            crate::lan_live::kick();
            Ok(ids.into_iter().next().unwrap_or_default())
        }
        Ok(Err(e)) => Err(enqueue_message(&e)),
        Err(e) => {
            crate::warn(format!("değişiklik kuyruğa yazılamadı: {e:#}"));
            Err(t("Değişiklik kaydedilemedi").to_string())
        }
    }
}

/// Hesapta yeni bir liste açar; telefon kimliği hemen kullanılabilir (bilgisayar aynı kimliği
/// alır). `(liste kimliği)` döner.
pub fn create_playlist(store: &Store, name: &str) -> Result<String, String> {
    let name = flowy_store::clean_playlist_name(name)
        .ok_or_else(|| t("Liste adı boş olamaz").to_string())?;
    let client_uid = uuid::Uuid::new_v4().to_string();
    enqueue_one(
        store,
        LibraryOp::PlaylistCreate {
            client_uid: client_uid.clone(),
            name,
        },
        0,
    )?;
    Ok(client_uid)
}

pub fn rename_playlist(store: &Store, playlist_id: &str, name: &str) -> Result<(), String> {
    let name = flowy_store::clean_playlist_name(name)
        .ok_or_else(|| t("Liste adı boş olamaz").to_string())?;
    enqueue_one(
        store,
        LibraryOp::PlaylistRename {
            playlist_id: playlist_id.to_string(),
            name,
        },
        0,
    )
    .map(|_| ())
}

/// Listeyi siler. İşlem birkaç saniye bekletilir: bu sürede "Geri al" listeyi hiç göndermeden
/// geri getirir (`undo_delete_playlist`); gittikten sonra yedek bilgisayarda durur.
pub fn delete_playlist(store: &Store, playlist_id: &str) -> Result<String, String> {
    enqueue_one(
        store,
        LibraryOp::PlaylistDelete {
            playlist_id: playlist_id.to_string(),
        },
        flowy_store::DELETE_UNDO_SECS,
    )
}

/// Sonuç: `Undone` (hiç gitmemişti, liste geri geldi), `Sent` (silme bilgisayara gitti, yedek
/// orada), `Gone` (liste bilgisayara hiç gitmemişti ve bekleme bitince iz bırakmadan kalktı).
#[derive(Debug, PartialEq, Eq)]
pub enum UndoDelete {
    Undone,
    Sent,
    Gone,
}

/// Henüz gitmemiş bir silmeyi geri alır.
pub fn undo_delete_playlist(store: &Store, op_id: &str) -> UndoDelete {
    let Some(home) = home_host(store) else {
        return UndoDelete::Sent;
    };
    if store.lan_outbox_cancel(&home, op_id).unwrap_or(false) {
        return UndoDelete::Undone;
    }
    let still_queued = store
        .lan_outbox_list(&home)
        .map(|ops| ops.iter().any(|o| o.op_id == op_id))
        .unwrap_or(true);
    if still_queued {
        UndoDelete::Sent
    } else {
        UndoDelete::Gone
    }
}

/// Listedeki bir satırı `after` şarkısının satırından sonraya (ya da `None`: başa) taşır.
pub fn move_entry(
    store: &Store,
    playlist_id: &str,
    track: &Track,
    occurrence: usize,
    after: Option<(&Track, usize)>,
) -> Result<(), String> {
    let home = home_host(store).ok_or_else(|| t("Ortak hesap bağlı değil").to_string())?;
    let entries = store
        .lan_mirror_playlist_entries_effective(&home, playlist_id)
        .map_err(|e| format!("{e:#}"))?;
    let find = |tr: &Track, occ: usize| -> Option<String> {
        let key = op_key(&home, tr)?;
        entries
            .iter()
            .filter(|e| entry_key(&e.json).as_ref() == Some(&key))
            .nth(occ)
            .and_then(|e| e.uid.clone())
    };
    let uid = find(track, occurrence)
        .ok_or_else(|| t("Satır bulunamadı; liste yenileniyor").to_string())?;
    let anchor = match after {
        None => flowy_store::Anchor::Start,
        Some((tr, occ)) => flowy_store::Anchor::After {
            entry_uid: find(tr, occ)
                .ok_or_else(|| t("Satır bulunamadı; liste yenileniyor").to_string())?,
        },
    };
    enqueue_one(
        store,
        LibraryOp::EntryMove {
            playlist_id: playlist_id.to_string(),
            entry_uid: uid,
            anchor,
        },
        0,
    )
    .map(|_| ())
}

fn entry_key(json: &str) -> Option<OpTrackKey> {
    match serde_json::from_str::<flowy_store::LanEntry>(json).ok()? {
        flowy_store::LanEntry::Local { track_id } => Some(OpTrackKey::HostLocal { track_id }),
        flowy_store::LanEntry::Ref { provider, id, .. } => {
            (provider == flowy_ytmusic::PROVIDER_ID).then_some(OpTrackKey::Ytmusic { id })
        }
    }
}

/// Bu hesap listesi (bilgisayar + liste kimliği) telefondan düzenlenebilir mi?
pub fn playlist_editable(store: &Store, host_id: &str) -> bool {
    home_host(store).as_deref() == Some(host_id)
}

/// Bekleyen/duraklayan/başarısız değişiklikleri anlatan kısa durum satırı; hiçbiri yoksa boş.
pub fn status_line(store: &Store, host_id: &str) -> String {
    if home_host(store).as_deref() != Some(host_id) {
        return String::new();
    }
    let s: OutboxSummary = store.lan_outbox_summary(host_id).unwrap_or_default();
    if s.paused > 0 {
        let n = s.paused.to_string();
        // The reason the waiting edits stopped decides what the owner is told to do.
        return match store
            .lan_outbox_pause_reason(host_id)
            .ok()
            .flatten()
            .as_deref()
        {
            Some("revoked") => tf(
                "{n} değişiklik duraklatıldı; bu bilgisayarla yeniden eşleş",
                &[("n", &n)],
            ),
            Some("backup_quota_full") => tf(
                "{n} liste silme bekliyor; bilgisayardaki silinen liste yedeği dolu (eski yedekler temizlenince devam eder)",
                &[("n", &n)],
            ),
            Some("client_id_conflict") | Some("client_id_mismatch") => tf(
                "{n} değişiklik duraklatıldı; bilgisayarda bu telefonun eski kaydını kaldır ya da yeniden eşleş",
                &[("n", &n)],
            ),
            _ => tf(
                "{n} değişiklik duraklatıldı; bilgisayarda düzenleme izni gerekli",
                &[("n", &n)],
            ),
        };
    }
    if s.failed > 0 {
        let n = s.failed.to_string();
        if s.failed_too_large {
            return tf(
                "{n} değişiklik gönderilemedi; silmek istediğin liste bilgisayardaki yedek için çok büyük, bilgisayardaki Flowy'den sil",
                &[("n", &n)],
            );
        }
        return if s.failed_quota {
            tf(
                "{n} değişiklik gönderilemedi; bilgisayardaki liste dolu",
                &[("n", &n)],
            )
        } else {
            tf(
                "{n} değişiklik gönderilemedi; sayfa yenilenince yeniden denenir",
                &[("n", &n)],
            )
        };
    }
    if s.waiting > 0 {
        return tf(
            "{n} değişiklik bilgisayara gönderilecek",
            &[("n", &s.waiting.to_string())],
        );
    }
    String::new()
}
