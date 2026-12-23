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

use crate::i18n::{t, tf, tn};

/// Bir beğeni dokunuşunun nereye gideceği.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum LikeRoute {
    /// Eski yol: telefonun kendi beğenisi (ortak hesap yok ya da şarkı hesaba yazılamaz).
    Local,
    /// Yalnız hesaba yazıldı; telefonda ayrıca bir şey yapılmaz.
    Account,
    /// Beğeni kaldırma: telefonun kendi beğenisi de kaldırılmalı (hesapta da varsa oradan
    /// kaldırma işlemi yazıldı). Beğenirken hiç dönmez.
    AccountAndLocal,
    /// İstenen durum zaten geçerli: hiçbir şey yazılmaz.
    Unchanged,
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

/// Bir beğeni isteğini yönlendirir. `want`: istenen durum (bildirim, widget); `None` kalbe
/// dokunmaktır (aç/kapat). İleti gerekiyorsa ikinci değerde döner.
///
/// Telefonda (Android) kararı ekranın kümeleri değil depo verir: bekleyen işlemler dahil gerçek
/// durum okunur, bu yüzden hızlı ikinci dokunuş ya da yinelenen istek eski kalbe bakıp ters
/// işlem yazmaz. Ortak hesap henüz yokken eşleşmiş ve bağlanılmış bir bilgisayar varsa beğeni o
/// bilgisayara (en son bağlananına) geçici hesap bağıyla yazılır; liste eklemeleriyle aynı
/// koşullu yol. Yazılan beğeni yalnız giden kutusundadır ve oradan ekranda görünür; telefona
/// ayrıca kopyalanmaz. Bilgisayar onu hiç almadan işlem silinir, bilgisayar unutulur ya da hesap
/// olmaktan çıkarsa depo onu aynı işlemde telefonun kendi beğenisine çevirir.
///
/// Masaüstünde `local` ve `mirror` (ekranın kümeleri) kullanılır; davranış ortak hesap
/// geldiğinden beri aynıdır.
pub fn route_like(
    store: &Store,
    track: &Track,
    local: bool,
    mirror: bool,
    want: Option<bool>,
) -> (LikeRoute, Option<String>) {
    route_like_with(
        store,
        track,
        local,
        mirror,
        want,
        cfg!(target_os = "android"),
    )
}

/// `host`un etkin beğenilerinde (bekleyen işlemler dahil) bu şarkı var mı? Tek dizinli arama.
fn host_likes(store: &Store, host: &str, track: &Track) -> bool {
    op_key(host, track).is_some_and(|key| store.lan_effective_has_like(host, &key))
}

/// Kalp isteği depo iş parçacığında mı işlenir: telefonda her zaman, masaüstünde yalnız başka bir
/// bilgisayar bu cihazın hesabıysa. Yoksa istek doğrudan çekirdeğe gider.
pub fn like_needs_store() -> bool {
    crate::pages::devices::service()
        .is_some_and(|s| cfg!(target_os = "android") || home_host(s.receiver().store()).is_some())
}

/// Bir kalp isteğinin telefondaki sonucu.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct PhoneLike {
    /// Telefonun kendi beğenisi değişti (çekirdek yeniden okumalı).
    pub local_changed: bool,
    pub message: Option<String>,
}

/// Telefonda bir şarkıyı `want` durumuna getirir: kararı verir ve bütün yazımları (giden kutusu,
/// telefonun kendi beğenisi) yapar. Depo iş parçacığında çağrılır; istekler orada sırayla
/// işlendiği için art arda dokunuşların sonuncusu geçerli olur.
pub fn like_on_phone(store: &Store, track: &Track, want: bool) -> PhoneLike {
    let (route, message) = route_like_with(store, track, false, false, Some(want), true);
    let write = match route {
        LikeRoute::Local if !want && !stored_hearts(store, track).0 => {
            // Yalnız hesap olmayan bir bilgisayarda beğenili.
            return PhoneLike {
                local_changed: false,
                message: Some(
                    t("Bu beğeni bilgisayardan geliyor; kaldırmak için bilgisayarda kaldır")
                        .to_string(),
                ),
            };
        }
        LikeRoute::Local => want,
        LikeRoute::AccountAndLocal => false,
        LikeRoute::Account | LikeRoute::Refused | LikeRoute::Unchanged => {
            return PhoneLike {
                local_changed: false,
                message,
            };
        }
    };
    let done = if write {
        store.like(track)
    } else {
        store.unlike(&track.provider, &track.id)
    };
    match done {
        Ok(()) => PhoneLike {
            local_changed: true,
            message,
        },
        Err(e) => {
            crate::warn(format!("beğeni yazılamadı: {e:#}"));
            PhoneLike {
                local_changed: false,
                message: Some(t("Değişiklik kaydedilemedi").to_string()),
            }
        }
    }
}

/// Telefonun kendi beğenisi ve bağlı bilgisayarların (bekleyen işlemler dahil) beğenisi,
/// depodan.
pub fn stored_hearts(store: &Store, track: &Track) -> (bool, bool) {
    (
        store.is_liked(&track.provider, &track.id).unwrap_or(false),
        store
            .lan_hosts()
            .unwrap_or_default()
            .iter()
            .any(|h| host_likes(store, &h.host_id, track)),
    )
}

/// [`route_like`] with the platform given explicitly (tests).
pub fn route_like_with(
    store: &Store,
    track: &Track,
    local: bool,
    mirror: bool,
    want: Option<bool>,
    phone: bool,
) -> (LikeRoute, Option<String>) {
    let (local, mirror) = if phone {
        stored_hearts(store, track)
    } else {
        (local, mirror)
    };
    let hearted = local || mirror;
    if want == Some(hearted) {
        return (LikeRoute::Unchanged, None);
    }
    let (home, provisional) = match home_host(store) {
        // A computer that never proved to be the account and cannot take ops (an older Flowy):
        // the like stays on the phone.
        Some(h) if phone && !takes_ops(store, &h) => return (LikeRoute::Local, None),
        Some(h) => (h, false),
        None if phone => match latest_host(store).filter(|h| ops_supported(store, h)) {
            Some(h) => (h, true),
            None => return (LikeRoute::Local, None),
        },
        None => return (LikeRoute::Local, None),
    };
    let Some(op) = op_track(&home, track) else {
        // Hesaba yazılamayan şarkı: telefonun kendi beğenisi. Yalnız hesapta beğenilmişse
        // (başka kaynaktan) kaldırma yolu yoktur.
        return (LikeRoute::Local, None);
    };
    // `mirror` is the union over every connected computer; only the account home's own like
    // can be removed through the outbox. A like that comes from another computer only keeps the
    // old "it comes from the computer" notice (the caller handles `Local`).
    let in_home = mirror && host_likes(store, &home, track);
    if mirror && !in_home && !local {
        return (LikeRoute::Local, None);
    }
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
        // The home is only tied once there is a writable like to queue (a failed tap leaves
        // no home behind).
        if provisional && let Err(msg) = provisional_check(store, &home) {
            return (LikeRoute::Refused, Some(msg));
        }
        match enqueue_with_home(store, &home, ops) {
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
    if hearted && local {
        (LikeRoute::AccountAndLocal, None)
    } else {
        (LikeRoute::Account, None)
    }
}

/// Telefondan yazılabilen liste kimliği: yazma protokolü (`library_ops`) yalnız UUID kimliklerini
/// kabul eder. Okunabilen ama bu biçimde olmayan (eski/başka uygulama) listeler düzenlenemez;
/// düzenleme eylemleri onlar için hiç sunulmaz.
pub fn list_writable(playlist_id: &str) -> bool {
    flowy_store::is_uuid_like(playlist_id)
}

fn require_writable(playlist_id: &str) -> Result<(), String> {
    if list_writable(playlist_id) {
        Ok(())
    } else {
        Err(t("Bu liste telefondan düzenlenemez").to_string())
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
        .filter(|p| list_writable(&p.playlist_id))
        .map(|p| (p.playlist_id, p.name))
        .collect();
    lists.sort_by_key(|(_, n)| n.to_lowercase());
    lists
}

/// Telefondaki "listeye ekle" seçicisinin bilgisayar bölümündeki bir satır.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AccountPickRow {
    /// Satırın ait olduğu bilgisayar: ekleme dokunuş anında yeniden seçilmez, hep bu bilgisayara gider.
    pub host_id: String,
    /// Bilgisayarın adı (satır etiketinde ve ipucunda gösterilir).
    pub host_label: String,
    /// Liste kimliği; yer tutucu satırda boş.
    pub id: String,
    pub name: String,
    pub count: u32,
    /// Seçilen şarkıların hepsi listede zaten var.
    pub contains: bool,
    /// Dokunulunca eklenir; değilse gri gösterilir ve dokunmak `hint` bildirimini açar.
    pub enabled: bool,
}

/// Seçicinin bilgisayar bölümü: satırlar ve (satırlar kapalıysa) nedenini anlatan ipucu.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct AccountPick {
    pub rows: Vec<AccountPickRow>,
    pub hint: String,
}

/// Eşleşmiş bir bilgisayar varken bilgisayardaki listeleri hiçbir zaman sessizce gizlemez:
/// düzenleme açıksa seçilebilir; ortak hesap yoksa (bu telefona izin verilmemiş) ya da bilgisayar
/// eskiyse gri ve bir ipucuyla gösterilir. Gösterilecek liste yoksa tek bir açıklama satırı döner.
pub fn account_pick(store: &Store, tracks: &[Track]) -> AccountPick {
    let hosts = store.lan_hosts().unwrap_or_default();
    if hosts.is_empty() {
        return AccountPick::default();
    }
    let label_of = |host: &str| -> String {
        hosts
            .iter()
            .find(|h| h.host_id == host)
            .map(|h| h.label.clone())
            .unwrap_or_default()
    };
    let listed = |host: &str, enabled: bool, home: Option<&str>| -> Vec<AccountPickRow> {
        let keys: Vec<OpTrackKey> = home
            .map(|h| tracks.iter().filter_map(|t| op_key(h, t)).collect())
            .unwrap_or_default();
        let mut v: Vec<AccountPickRow> = store
            .lan_mirror_playlists(host)
            .unwrap_or_default()
            .into_iter()
            .filter(|p| {
                if enabled {
                    list_writable(&p.playlist_id)
                } else {
                    flowy_store::is_lan_list_id(&p.playlist_id)
                }
            })
            .map(|p| {
                let contains = enabled
                    && !keys.is_empty()
                    && store
                        .lan_effective_entries(host, &p.playlist_id, usize::MAX)
                        .map(|js| {
                            let have: Vec<OpTrackKey> =
                                js.iter().filter_map(|j| entry_key(&j.json)).collect();
                            keys.iter().all(|k| have.contains(k))
                        })
                        .unwrap_or(false);
                AccountPickRow {
                    host_id: host.to_string(),
                    host_label: label_of(host),
                    id: p.playlist_id,
                    name: p.name,
                    count: p.track_count,
                    contains,
                    enabled,
                }
            })
            .collect();
        v.sort_by_key(|r| r.name.to_lowercase());
        v
    };
    match home_host(store) {
        // Bilgisayar bu işlemi açıkça bilmiyorsa (yetenek listesi dolu ama liste düzenleme yok).
        Some(home) if !host_may_edit_lists(store, &home) => {
            let mut rows = listed(&home, false, None);
            if rows.is_empty() {
                rows.push(placeholder_row(&home, &label_of(&home)));
            }
            AccountPick {
                rows,
                hint: t("Bilgisayardaki Flowy bu işlemi henüz desteklemiyor; bilgisayarı güncelle")
                    .to_string(),
            }
        }
        Some(home) => AccountPick {
            rows: listed(&home, true, Some(&home)),
            hint: pending_permission_hint(store, &home, &label_of(&home)),
        },
        None => {
            // Henüz ortak hesap değil (izin onayı gelmedi, bilgisayar çevrimdışı ya da izin kapalı):
            // en son bağlanan bilgisayarın telefonun bildiği listeleri yine seçilebilir; eklemeler
            // giden kutusunda bekler ve izin/bağlantı gelince sırayla gider.
            let Some(host) = latest_host(store) else {
                // Hiçbir bilgisayara hiç ulaşılmadı.
                return AccountPick {
                    rows: vec![placeholder_row("", "")],
                    hint: connect_once_hint(),
                };
            };
            let label = label_of(&host);
            if !ops_supported(store, &host) {
                let mut rows = listed(&host, false, None);
                if rows.is_empty() {
                    rows.push(placeholder_row(&host, &label));
                }
                return AccountPick {
                    rows,
                    hint: t(
                        "Bilgisayardaki Flowy bu işlemi henüz desteklemiyor; bilgisayarı güncelle",
                    )
                    .to_string(),
                };
            }
            let mut rows = listed(&host, true, Some(&host));
            let mut hint = edit_permission_hint(&label);
            if rows.is_empty() {
                // Bağlanıldı ama paylaşılan liste yok: diğer listeler izinden sonra gelir.
                rows.push(placeholder_row(&host, &label));
                hint = shared_only_hint();
            }
            AccountPick { rows, hint }
        }
    }
}

/// Bilgisayarın yetenek listesi biliniyorsa liste düzenlemeyi içermeli; bilinmiyorsa (henüz
/// hello alınmadı) engellenmez.
fn host_may_edit_lists(store: &Store, host: &str) -> bool {
    store.lan_host_caps(host).is_empty() || playlists_supported(store, host)
}

/// Ortak hesap bağlıyken: bekleyen eklemeler izin yüzünden duraklıysa nedeni söyler.
fn pending_permission_hint(store: &Store, home: &str, label: &str) -> String {
    match store
        .lan_outbox_pause_reason(home)
        .ok()
        .flatten()
        .as_deref()
    {
        Some("edits_off") => edit_permission_hint(label),
        _ => String::new(),
    }
}

/// Bilgisayar kitaplık işlemlerini alabildiğini söyledi mi? Hiç söylememiş (eski Flowy, ya da
/// henüz konuşulmamış) bir bilgisayar hesap seçilmez.
pub fn ops_supported(store: &Store, host_id: &str) -> bool {
    store
        .lan_host_caps(host_id)
        .iter()
        .any(|c| c == flowy_lan::wire::CAP_LIBRARY_OPS)
}

/// Hesap bilgisayarına işlem yazılabilir mi: hesap olduğu kesinleşmiş ya da işlemleri biliyor.
fn takes_ops(store: &Store, home: &str) -> bool {
    ops_supported(store, home)
        || store
            .lan_host_sync(home)
            .ok()
            .flatten()
            .is_some_and(|s| s.mirror_scope == "account")
}

/// Bir bilgisayar daha önce bağlandıysa en son bağlananı.
fn latest_host(store: &Store) -> Option<String> {
    store
        .lan_hosts()
        .unwrap_or_default()
        .into_iter()
        .filter_map(|h| h.refreshed_at.map(|r| (r, h.host_id)))
        .max()
        .map(|(_, id)| id)
}

/// Ortak hesap yoksa, `host`un geçici hesap olarak kurulabilip kurulamayacağını denetler (hiçbir
/// şey yazmaz). Yalnız eşleşmiş ve en az bir kez bağlanılmış bilgisayar olabilir; başka bir
/// bilgisayar zaten hesapsa `Err`. Bağın kendisi, ilk kuyruk yazımıyla AYNI işlemde
/// (`lan_outbox_enqueue_provisional`) kurulur: yazım başarısız olursa bağ kalmaz. Bilgisayar
/// `hello`da düzenlemeye izin verince bağ kesinleşir ve bekleyenler sırayla gider; izin yoksa
/// `edits_off` ile duraklar, hiçbiri düşmez.
fn provisional_check(store: &Store, host: &str) -> Result<(), String> {
    match home_host(store) {
        Some(h) if h == host => Ok(()),
        Some(_) => Err(t("Bu liste telefondan düzenlenemez").to_string()),
        None => {
            let known = store
                .lan_host(host)
                .ok()
                .flatten()
                .is_some_and(|h| h.refreshed_at.is_some());
            if !known {
                Err(t("Ortak hesap bağlı değil").to_string())
            } else if !ops_supported(store, host) {
                Err(
                    t("Bilgisayardaki Flowy bu işlemi henüz desteklemiyor; bilgisayarı güncelle")
                        .to_string(),
                )
            } else {
                Ok(())
            }
        }
    }
}

/// Kuyruğa yazar; hesap henüz yoksa `host` aynı işlemde geçici hesap olur.
fn enqueue_with_home(
    store: &Store,
    host: &str,
    ops: Vec<LibraryOp>,
) -> anyhow::Result<Result<Vec<String>, EnqueueError>> {
    if home_host(store).is_none() {
        store.lan_outbox_enqueue_provisional(host, ops)
    } else {
        store.lan_outbox_enqueue(host, ops)
    }
}

fn connect_once_hint() -> String {
    t("Bilgisayar listelerini görmek için telefonu bir kez aynı Wi-Fi'de bilgisayara bağla")
        .to_string()
}

fn placeholder_row(host: &str, label: &str) -> AccountPickRow {
    AccountPickRow {
        host_id: host.to_string(),
        host_label: label.to_string(),
        id: String::new(),
        name: t("Bilgisayardaki listeler").to_string(),
        count: 0,
        contains: false,
        enabled: false,
    }
}

/// Eklemeler bilgisayarın iznini beklerken gösterilen yönlendirme.
pub fn edit_permission_hint(host_label: &str) -> String {
    tf(
        "Eklemeler telefonda bekler; “{host}” izin verip aynı ağda olunca gönderilir. İzin için o bilgisayarda Ayarlar → Cihazlar → bu telefon → 'Kitaplığı düzenleyebilir' seçeneğini aç.",
        &[("host", &host_label)],
    )
}

/// Bağlanılmış ama yalnız paylaşılan listeler bilinen bilgisayar.
fn shared_only_hint() -> String {
    t("Bilgisayardaki diğer listeler, bilgisayar bu telefona 'Kitaplığı düzenleyebilir' izni verdikten sonraki ilk bağlantıda gelir.")
        .to_string()
}

/// Satır etiketi: liste adı ve bilgisayarın adı.
pub fn row_label(r: &AccountPickRow) -> String {
    tf(
        "{name} ({host})",
        &[("name", &r.name), ("host", &r.host_label)],
    )
}

/// `tracks` şarkılarını hesabın `playlist_id` listesinin sonuna ekler. Hesaba yazılamayan
/// (telefonun yerel dosyası) şarkılar atlanır; kaç tanesi eklendiği döner.
pub fn add_to_playlist(
    store: &Store,
    host: &str,
    playlist_id: &str,
    tracks: &[Track],
) -> Result<usize, String> {
    require_writable(playlist_id)?;
    // Seçicinin gösterdiği bilgisayar ve liste hâlâ geçerli mi? Başka bir bilgisayara asla
    // yazılmaz; liste o bilgisayarın aynasında yoksa işlem hiç kuyruğa girmez.
    if home_host(store).is_some_and(|h| h != host)
        || !store
            .lan_mirror_playlists(host)
            .unwrap_or_default()
            .iter()
            .any(|p| p.playlist_id == playlist_id)
    {
        return Err(t("Bu liste telefondan düzenlenemez").to_string());
    }
    let home = host.to_string();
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
    // Hesap bağı yalnız yazılabilir bir ekleme varken ve ilk kuyruk yazımıyla aynı işlemde
    // kurulur (başarısız deneme bağ bırakmaz).
    provisional_check(store, &home)?;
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
    match enqueue_with_home(store, &home, ops) {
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

/// Satır bulunamadı ya da değişti: işlem yazılmaz, çağıran listeyi yeniler.
pub fn row_changed() -> String {
    t("Satır bulunamadı; liste yenileniyor").to_string()
}

/// Satır kimliği (UID) hâlâ etkin görünümde ve aynı şarkıya mı ait? Satır oluşturulurken
/// taşınan UID burada doğrulanır; yeniden sıralanmış bir aynada şarkının başka bir kopyası
/// asla seçilmez.
fn row_is_current(
    entries: &[flowy_store::EffectiveEntry],
    home: &str,
    uid: &str,
    track: &Track,
) -> bool {
    let Some(key) = op_key(home, track) else {
        return false;
    };
    entries
        .iter()
        .any(|e| e.uid.as_deref() == Some(uid) && entry_key(&e.json).as_ref() == Some(&key))
}

/// Hesap listesinden, satır oluşturulurken taşınan `uid` ile tek satır çıkarır. UID yoksa ya da
/// artık aynı şarkıya ait değilse hiçbir şey yazılmaz.
pub fn remove_entry(
    store: &Store,
    playlist_id: &str,
    uid: &str,
    track: &Track,
) -> Result<(), String> {
    require_writable(playlist_id)?;
    let home = home_host(store).ok_or_else(|| t("Ortak hesap bağlı değil").to_string())?;
    let entries = store
        .lan_mirror_playlist_entries_effective(&home, playlist_id)
        .map_err(|e| format!("{e:#}"))?;
    if !row_is_current(&entries, &home, uid, track) {
        return Err(row_changed());
    }
    let key = op_key(&home, track).ok_or_else(row_changed)?;
    let op = LibraryOp::EntryRemove {
        playlist_id: playlist_id.to_string(),
        entry_uid: uid.to_string(),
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
    require_writable(playlist_id)?;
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
    require_writable(playlist_id)?;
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

/// Listedeki bir satırı (`uid`) `after` satırından sonraya (`None`: başa) taşır. İki UID de
/// satır oluşturulurken taşınmıştır ve burada hâlâ aynı şarkıya ait olduğu doğrulanır.
pub fn move_entry(
    store: &Store,
    playlist_id: &str,
    row: (&str, &Track),
    after: Option<(&str, &Track)>,
) -> Result<(), String> {
    require_writable(playlist_id)?;
    let home = home_host(store).ok_or_else(|| t("Ortak hesap bağlı değil").to_string())?;
    let entries = store
        .lan_mirror_playlist_entries_effective(&home, playlist_id)
        .map_err(|e| format!("{e:#}"))?;
    if !row_is_current(&entries, &home, row.0, row.1) {
        return Err(row_changed());
    }
    let anchor = match after {
        None => flowy_store::Anchor::Start,
        Some((uid, tr)) => {
            if !row_is_current(&entries, &home, uid, tr) {
                return Err(row_changed());
            }
            flowy_store::Anchor::After {
                entry_uid: uid.to_string(),
            }
        }
    };
    enqueue_one(
        store,
        LibraryOp::EntryMove {
            playlist_id: playlist_id.to_string(),
            entry_uid: row.0.to_string(),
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
    let mut s: OutboxSummary = store.lan_outbox_summary(host_id).unwrap_or_default();
    if home_host(store).as_deref() != Some(host_id) {
        // Artık hesap değil: yalnız ona hiç gönderilemeyecek değişiklikler söylenir.
        s = OutboxSummary {
            failed: s.failed,
            ..Default::default()
        };
    }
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
            Some("edits_off") => {
                let label = store
                    .lan_host(host_id)
                    .ok()
                    .flatten()
                    .map(|h| h.label)
                    .unwrap_or_default();
                tn(
                    "{n} değişiklik “{host}” bilgisayarının izni bekliyor: Ayarlar → Cihazlar → bu telefon → 'Kitaplığı düzenleyebilir'",
                    s.paused,
                )
                .replace("{host}", &label)
            }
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

#[cfg(test)]
mod tests {
    use super::*;
    use flowy_plugin_api::ArtistRef;

    const HOST: &str = "11111111-1111-4111-8111-111111111111";
    const LIST: &str = "22222222-2222-4222-8222-222222222222";

    fn yt(id: &str) -> Track {
        Track {
            provider: "ytmusic".into(),
            id: id.into(),
            title: id.into(),
            artists: vec![ArtistRef {
                id: None,
                name: "A".into(),
            }],
            album: None,
            duration_ms: Some(1000),
            thumbnails: Vec::new(),
            explicit: false,
            view_count: None,
        }
    }

    fn entry(id: &str) -> String {
        serde_json::json!({
            "kind": "ref", "provider": "ytmusic", "id": id, "title": id,
            "artists": ["A"], "album": null, "duration_ms": null
        })
        .to_string()
    }

    fn uid() -> String {
        uuid::Uuid::new_v4().to_string()
    }

    /// An account home host whose mirror of `LIST` holds `rows` (video id, uid) in that order.
    fn mirror(store: &Store, list: &str, rows: &[(&str, &str)]) {
        let snap = store.lan_mirror_begin(HOST).unwrap();
        store
            .lan_mirror_put_playlist(
                HOST,
                snap,
                &flowy_store::MirrorPlaylist {
                    playlist_id: list.into(),
                    name: "Liste".into(),
                    track_count: rows.len() as u32,
                },
            )
            .unwrap();
        for (i, (id, u)) in rows.iter().enumerate() {
            store
                .lan_mirror_put_entry_uid(HOST, snap, list, i as i64, &entry(id), Some(u))
                .unwrap();
        }
        store.lan_mirror_activate(HOST, snap, 1, "dev").unwrap();
    }

    fn account() -> Store {
        let store = Store::open_in_memory().unwrap();
        store
            .lan_host_put(&flowy_store::LanHostRecord {
                host_id: HOST.into(),
                label: "PC".into(),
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
        store.lan_set_account_home(HOST).unwrap();
        speaks_ops(&store, HOST);
        store
    }

    fn removed_uids(store: &Store) -> Vec<String> {
        store
            .lan_outbox_list(HOST)
            .unwrap()
            .into_iter()
            .filter(|o| o.kind == "entry_remove")
            .filter_map(|o| o.raw.op["entry_uid"].as_str().map(str::to_string))
            .collect()
    }

    /// Z6: A1, B, A2 is shown; the mirror then reorders to A2, A1, B. A menu opened on A1
    /// carries A1's UID, so the removal can only ever take A1 (or nothing), never A2.
    #[test]
    fn a_menu_row_keeps_its_own_entry_even_when_the_mirror_reorders() {
        let store = account();
        let (a1, b, a2) = (uid(), uid(), uid());
        mirror(
            &store,
            LIST,
            &[
                ("ytvideo0001", &a1),
                ("ytvideo0002", &b),
                ("ytvideo0001", &a2),
            ],
        );
        // The mirror reorders while the menu is open.
        mirror(
            &store,
            LIST,
            &[
                ("ytvideo0001", &a2),
                ("ytvideo0001", &a1),
                ("ytvideo0002", &b),
            ],
        );
        remove_entry(&store, LIST, &a1, &yt("ytvideo0001")).unwrap();
        assert_eq!(removed_uids(&store), vec![a1.clone()]);
        // Gone from the mirror altogether: refused, nothing is written.
        mirror(&store, LIST, &[("ytvideo0001", &a2), ("ytvideo0002", &b)]);
        let before = store.lan_outbox_list(HOST).unwrap().len();
        let err = remove_entry(&store, LIST, &a1, &yt("ytvideo0001")).unwrap_err();
        assert_eq!(err, row_changed());
        // The UID now names a different song: refused too.
        assert!(remove_entry(&store, LIST, &b, &yt("ytvideo0001")).is_err());
        assert_eq!(store.lan_outbox_list(HOST).unwrap().len(), before);
        assert!(!removed_uids(&store).contains(&a2));
    }

    #[test]
    fn a_move_names_the_rows_by_their_entry_ids_and_refuses_a_changed_row() {
        let store = account();
        let (a1, b, a2) = (uid(), uid(), uid());
        mirror(
            &store,
            LIST,
            &[
                ("ytvideo0001", &a1),
                ("ytvideo0002", &b),
                ("ytvideo0001", &a2),
            ],
        );
        move_entry(
            &store,
            LIST,
            (&a2, &yt("ytvideo0001")),
            Some((&a1, &yt("ytvideo0001"))),
        )
        .unwrap();
        let moves: Vec<_> = store
            .lan_outbox_list(HOST)
            .unwrap()
            .into_iter()
            .filter(|o| o.kind == "entry_move")
            .collect();
        assert_eq!(moves.len(), 1);
        assert_eq!(moves[0].raw.op["entry_uid"], a2.as_str());
        // The anchor row changed: nothing is queued.
        assert!(
            move_entry(
                &store,
                LIST,
                (&a2, &yt("ytvideo0001")),
                Some((&b, &yt("ytvideo0001")))
            )
            .is_err()
        );
        assert!(move_entry(&store, LIST, (&uid(), &yt("ytvideo0001")), None).is_err());
        assert_eq!(
            store
                .lan_outbox_list(HOST)
                .unwrap()
                .iter()
                .filter(|o| o.kind == "entry_move")
                .count(),
            1
        );
    }

    /// Z9: a list the write protocol cannot name (not a UUID) is readable but never editable.
    #[test]
    fn only_lists_the_write_protocol_can_name_are_editable() {
        let store = account();
        let u = uid();
        mirror(&store, "list-1", &[("ytvideo0001", &u)]);
        assert!(!list_writable("list-1"));
        assert!(!list_writable("a/b"));
        assert!(list_writable(LIST));
        assert!(remove_entry(&store, "list-1", &u, &yt("ytvideo0001")).is_err());
        assert!(add_to_playlist(&store, HOST, "list-1", &[yt("ytvideo0001")]).is_err());
        assert!(rename_playlist(&store, "list-1", "x").is_err());
        assert!(delete_playlist(&store, "list-1").is_err());
        assert!(store.lan_outbox_list(HOST).unwrap().is_empty());
        // The "add to list" picker offers no dead entries either.
        assert!(account_playlists(&store).is_empty());
    }

    /// Bilgisayar `hello`da kitaplık işlemlerini bildiğini söyledi.
    fn speaks_ops(store: &Store, host: &str) {
        use flowy_lan::wire::{CAP_LIBRARY_OPS, CAP_LIBRARY_PLAYLISTS};
        store.lan_host_caps_put(
            host,
            &[
                CAP_LIBRARY_OPS.to_string(),
                CAP_LIBRARY_PLAYLISTS.to_string(),
            ],
        );
    }

    fn paired_only(store: &Store, refreshed_at: Option<i64>) {
        speaks_ops(store, HOST);
        store
            .lan_host_put(&flowy_store::LanHostRecord {
                host_id: HOST.into(),
                label: "PC".into(),
                address: "10.0.0.2".into(),
                port: 1,
                fingerprint: String::new(),
                device_id: "dev".into(),
                paired_at: 0,
                active_snapshot: None,
                catalog_revision: 0,
                refreshed_at,
                stale: false,
            })
            .unwrap();
    }

    /// Bilgisayardan bir kez katalog alınmış gibi işaretler (`refreshed_at` dolar).
    fn connected(store: &Store, host: &str) {
        let snap = store.lan_mirror_begin(host).unwrap();
        let dev = store.lan_host(host).unwrap().unwrap().device_id;
        store.lan_mirror_activate(host, snap, 1, &dev).unwrap();
    }

    /// Eşleşmiş ama henüz ortak hesap olmayan bilgisayar (izin onayı yok): bilinen listeler
    /// seçilebilir; ekleme giden kutusunda bekler, bilgisayar ortak hesap olur ve liste
    /// ekranda hemen görünür.
    #[test]
    fn picker_offers_known_computer_lists_before_the_home_is_confirmed() {
        let store = Store::open_in_memory().unwrap();
        paired_only(&store, Some(1));
        let u = uid();
        mirror(&store, LIST, &[("ytvideo0001", &u)]);
        assert!(home_host(&store).is_none());
        let track = yt("ytvideo0002");
        let before = account_pick(&store, std::slice::from_ref(&track));
        assert_eq!(before.hint, edit_permission_hint("PC"));
        assert_eq!(before.rows[0].host_id, HOST);
        assert_eq!(row_label(&before.rows[0]), "Liste (PC)");
        assert_eq!(before.rows.len(), 1, "liste gizlenmez");
        assert_eq!(before.rows[0].id, LIST);
        assert!(before.rows[0].enabled && !before.rows[0].contains);
        assert!(
            home_host(&store).is_none(),
            "seçici bağı kendiliğinden kurmaz"
        );
        add_to_playlist(&store, HOST, LIST, std::slice::from_ref(&track)).unwrap();
        assert_eq!(home_host(&store).as_deref(), Some(HOST));
        let ops = store.lan_outbox_list(HOST).unwrap();
        assert_eq!(ops.len(), 1);
        assert_eq!(ops[0].kind, "entries_add");
        assert_eq!(ops[0].state, "pending");
        let after = account_pick(&store, std::slice::from_ref(&track));
        assert!(after.rows[0].enabled && after.rows[0].contains);
    }

    fn tap(store: &Store, track: &Track) -> LikeRoute {
        // Ekranın kümeleri hep boş (bayat) verilir: telefonda kararı depo verir.
        route_like_with(store, track, false, false, None, true).0
    }

    fn set(store: &Store, track: &Track, want: bool) -> LikeRoute {
        route_like_with(store, track, false, false, Some(want), true).0
    }

    fn op_kinds(store: &Store) -> Vec<String> {
        store
            .lan_outbox_list(HOST)
            .unwrap()
            .into_iter()
            .map(|o| o.kind)
            .collect()
    }

    /// Telefon bir bilgisayarla eşleşmişken (hesap henüz yok) beğeni yalnız o bilgisayarın giden
    /// kutusuna yazılır ve oradan görünür; telefona kopyalanmaz. Eşleşme yoksa ya da şarkı
    /// yazılamıyorsa yerel kalır, masaüstünde geçici bağ kurulmaz.
    #[test]
    fn a_phone_like_goes_to_the_paired_computers_outbox_only() {
        let track = yt("ytvideo0002");
        let none = Store::open_in_memory().unwrap();
        assert_eq!(tap(&none, &track), LikeRoute::Local);
        let store = Store::open_in_memory().unwrap();
        paired_only(&store, Some(1));
        connected(&store, HOST);
        // Desktop build: the provisional home is a phone thing.
        assert_eq!(
            route_like_with(&store, &track, false, false, None, false),
            (LikeRoute::Local, None)
        );
        // A phone-local file is not writable: local, no home left behind.
        let file = Track {
            provider: "local".into(),
            ..yt("x")
        };
        assert_eq!(tap(&store, &file), LikeRoute::Local);
        // Removing a like that exists only on the phone queues nothing and ties no home.
        store.like(&track).unwrap();
        assert_eq!(tap(&store, &track), LikeRoute::AccountAndLocal);
        store.unlike("ytmusic", &track.id).unwrap();
        assert!(home_host(&store).is_none());

        assert_eq!(tap(&store, &track), LikeRoute::Account);
        assert_eq!(home_host(&store).as_deref(), Some(HOST));
        assert_eq!(op_kinds(&store), ["like_set"]);
        assert!(!store.is_liked("ytmusic", &track.id).unwrap());
        assert_eq!(stored_hearts(&store, &track), (false, true));
        // The unlike before anything left the phone folds the like away.
        assert_eq!(tap(&store, &track), LikeRoute::Account);
        assert!(op_kinds(&store).is_empty());
        assert_eq!(stored_hearts(&store, &track), (false, false));
        // A like that already left stays a row; the unlike goes after it, in order.
        tap(&store, &track);
        let taken = store.lan_outbox_take_batch(HOST, 50, 1 << 20).unwrap();
        store
            .lan_outbox_retry_later(HOST, &[taken[0].op_id.clone()], false, true)
            .unwrap();
        tap(&store, &track);
        assert_eq!(op_kinds(&store), ["like_set", "like_unset"]);
    }

    /// D2: işlemleri bilmeyen (eski) bir bilgisayar hesap seçilmez; beğeni telefonda kalır.
    #[test]
    fn a_computer_that_cannot_take_edits_never_becomes_the_home() {
        let store = Store::open_in_memory().unwrap();
        paired_only(&store, Some(1));
        let u = uid();
        mirror(&store, LIST, &[("ytvideo0001", &u)]);
        store.lan_host_caps_put(HOST, &[]);
        let track = yt("ytvideo0002");
        assert_eq!(tap(&store, &track), LikeRoute::Local);
        assert!(add_to_playlist(&store, HOST, LIST, std::slice::from_ref(&track)).is_err());
        let pick = account_pick(&store, std::slice::from_ref(&track));
        assert!(!pick.rows[0].enabled && !pick.hint.is_empty());
        assert!(home_host(&store).is_none());
        // One an older build chose anyway, before it ever answered as the account.
        store.lan_set_account_home(HOST).unwrap();
        assert_eq!(tap(&store, &track), LikeRoute::Local);
        assert!(store.lan_outbox_list(HOST).unwrap().is_empty());
    }

    /// D3, D7: her dokunuş istediği durumu taşır; sırayla işlenince sonuncusu geçerlidir ve hem
    /// telefonda hem hesapta duran beğeni tek dokunuşla ikisinden de kalkar.
    #[test]
    fn taps_are_applied_in_order_and_clear_both_places() {
        let store = Store::open_in_memory().unwrap();
        paired_only(&store, Some(1));
        connected(&store, HOST);
        let track = yt("ytvideo0002");
        for want in [true, false, true, false, true] {
            assert_eq!(like_on_phone(&store, &track, want).message, None);
        }
        assert_eq!(op_kinds(&store), ["like_set"]);
        assert_eq!(stored_hearts(&store, &track), (false, true));
        store.like(&track).unwrap();
        let r = like_on_phone(&store, &track, false);
        assert!(r.local_changed);
        assert_eq!(stored_hearts(&store, &track), (false, false));
        // Without a computer the phone's own like follows the taps.
        let alone = Store::open_in_memory().unwrap();
        assert!(like_on_phone(&alone, &track, true).local_changed);
        assert!(!like_on_phone(&alone, &track, true).local_changed);
        assert!(alone.is_liked("ytmusic", &track.id).unwrap());
        assert!(like_on_phone(&alone, &track, false).local_changed);
        assert!(!alone.is_liked("ytmusic", &track.id).unwrap());
    }

    /// G8: hesap olmaktan çıkan bilgisayarın sayfası, ona hiç gitmeyecek değişiklikleri söyler.
    #[test]
    fn a_former_home_still_tells_about_the_edits_it_will_never_get() {
        let store = account();
        let u = uid();
        mirror(&store, LIST, &[("ytvideo0001", &u)]);
        remove_entry(&store, LIST, &u, &yt("ytvideo0001")).unwrap();
        let other = "33333333-3333-4333-8333-333333333333";
        let mut h = store.lan_host(HOST).unwrap().unwrap();
        h.host_id = other.into();
        store.lan_host_put(&h).unwrap();
        store.lan_set_account_home(other).unwrap();
        assert!(status_line(&store, HOST).contains('1'));
        assert!(status_line(&store, other).is_empty());
    }

    /// M-05: aynı `SetLike(true)` iki kez gelir (bildirim), ekran henüz yenilenmemiştir: ikincisi
    /// hiçbir şey yazmaz. `SetLike(false)` için de aynısı.
    #[test]
    fn a_repeated_set_like_request_is_idempotent() {
        let store = Store::open_in_memory().unwrap();
        paired_only(&store, Some(1));
        connected(&store, HOST);
        let track = yt("ytvideo0002");
        assert_eq!(set(&store, &track, true), LikeRoute::Account);
        assert_eq!(set(&store, &track, true), LikeRoute::Unchanged);
        assert_eq!(op_kinds(&store), ["like_set"]);
        // The request that left is still the like: a repeat does not undo it either.
        store.lan_outbox_take_batch(HOST, 50, 1 << 20).unwrap();
        assert_eq!(set(&store, &track, true), LikeRoute::Unchanged);
        assert_eq!(set(&store, &track, false), LikeRoute::Account);
        assert_eq!(set(&store, &track, false), LikeRoute::Unchanged);
        assert_eq!(op_kinds(&store), ["like_set", "like_unset"]);
        // The phone's own like counts, with or without a computer.
        let own = yt("ytvideo0003");
        store.like(&own).unwrap();
        assert_eq!(set(&store, &own, true), LikeRoute::Unchanged);
        let alone = Store::open_in_memory().unwrap();
        alone.like(&own).unwrap();
        assert_eq!(set(&alone, &own, true), LikeRoute::Unchanged);
        assert_eq!(set(&alone, &own, false), LikeRoute::Local);
    }

    /// H-02: masaüstünde kalp boş görünür (bilgisayar beğenileri orada kalbe katılmaz); boş
    /// kalbe basmak 0.5.2'deki gibi beğenir, öteki bilgisayardaki beğeniyi kaldırmaz.
    #[test]
    fn an_empty_heart_on_the_desktop_never_removes_the_other_computers_like() {
        let store = account();
        let track = yt("ytvideo0002");
        let snap = store.lan_mirror_begin(HOST).unwrap();
        store
            .lan_mirror_put_like(HOST, snap, 0, &entry(&track.id))
            .unwrap();
        store.lan_mirror_activate(HOST, snap, 1, "dev").unwrap();
        assert_eq!(
            route_like_with(&store, &track, false, false, None, false),
            (LikeRoute::Account, None)
        );
        assert_eq!(op_kinds(&store), ["like_set"]);
        // On the phone the same heart is full: the tap removes it there.
        let phone = account();
        let snap = phone.lan_mirror_begin(HOST).unwrap();
        phone
            .lan_mirror_put_like(HOST, snap, 0, &entry(&track.id))
            .unwrap();
        phone.lan_mirror_activate(HOST, snap, 1, "dev").unwrap();
        assert_eq!(tap(&phone, &track), LikeRoute::Account);
        assert_eq!(op_kinds(&phone), ["like_unset"]);
    }

    /// H-01: bekleyenler silinince beğeni telefonun kendi beğenisi olur ve sonradan hiçbir
    /// bilgisayarın listesi onu silmez.
    #[test]
    fn discarded_likes_stay_on_the_phone_and_no_computer_takes_them_away() {
        let store = Store::open_in_memory().unwrap();
        paired_only(&store, Some(1));
        connected(&store, HOST);
        let track = yt("ytvideo0002");
        tap(&store, &track);
        store.lan_outbox_pause(HOST, "edits_off").unwrap();
        assert_eq!(store.lan_outbox_discard_unsent(HOST).unwrap(), 1);
        assert_eq!(stored_hearts(&store, &track), (true, false));
        // The computer allows edits later and shows the very same like.
        store.lan_set_mirror_scope(HOST, "account").unwrap();
        let snap = store.lan_mirror_begin(HOST).unwrap();
        store
            .lan_mirror_put_like(HOST, snap, 0, &entry(&track.id))
            .unwrap();
        store
            .lan_account_activate(HOST, snap, 1, "dev", 0, "g")
            .unwrap();
        assert!(store.is_liked("ytmusic", &track.id).unwrap());
    }

    /// 0.5.2 review L1: the provisional home and the first queue write are one transaction: a
    /// write the queue refuses leaves no home behind; a good one makes it.
    #[test]
    fn a_refused_first_queue_write_leaves_no_provisional_home() {
        let store = Store::open_in_memory().unwrap();
        paired_only(&store, Some(1));
        connected(&store, HOST);
        let huge = LibraryOp::PlaylistRename {
            playlist_id: LIST.into(),
            name: "x".repeat(100 * 1024),
        };
        let r = store
            .lan_outbox_enqueue_provisional(HOST, vec![huge])
            .unwrap();
        assert_eq!(r.unwrap_err(), EnqueueError::TooLarge);
        assert!(home_host(&store).is_none(), "no home after a refused write");
        let ok = LibraryOp::LikeSet {
            track: op_track(HOST, &yt("ytvideo0002")).unwrap(),
        };
        assert!(
            store
                .lan_outbox_enqueue_provisional(HOST, vec![ok])
                .unwrap()
                .is_ok()
        );
        assert_eq!(home_host(&store).as_deref(), Some(HOST));
        // A host never reached cannot become the home this way.
        let (s2, _) = (Store::open_in_memory().unwrap(), ());
        paired_only(&s2, None);
        let op = LibraryOp::LikeSet {
            track: op_track(HOST, &yt("ytvideo0003")).unwrap(),
        };
        assert!(
            s2.lan_outbox_enqueue_provisional(HOST, vec![op])
                .unwrap()
                .is_err()
        );
        assert!(home_host(&s2).is_none());
    }

    /// Hiç liste bilinmiyorsa tek gri açıklama satırı; "aynı Wi-Fi'de bağla" yalnız bilgisayara
    /// hiç ulaşılmadıysa, bağlanılmışsa paylaşım/izin gerçeği söylenir.
    #[test]
    fn picker_shows_one_explanatory_row_with_a_truthful_hint() {
        let none = account_pick(&Store::open_in_memory().unwrap(), &[yt("ytvideo0001")]);
        assert!(none.rows.is_empty() && none.hint.is_empty());
        let store = Store::open_in_memory().unwrap();
        paired_only(&store, None);
        let p = account_pick(&store, &[yt("ytvideo0001")]);
        assert_eq!(p.rows.len(), 1);
        assert!(p.rows[0].id.is_empty() && !p.rows[0].enabled);
        assert!(p.hint.contains("Wi-Fi"), "hiç ulaşılmadı");
        connected(&store, HOST);
        let p = account_pick(&store, &[yt("ytvideo0001")]);
        assert_eq!(p.rows.len(), 1);
        assert!(!p.rows[0].enabled && p.rows[0].host_id == HOST);
        assert!(
            !p.hint.contains("Wi-Fi"),
            "bağlanılmış telefona Wi-Fi denmez"
        );
        assert_eq!(p.hint, shared_only_hint());
    }

    /// O1/D1: satır kendi bilgisayarını taşır; yanlış bilgisayar ya da aynada olmayan liste
    /// reddedilir, başarısız ekleme hesap bağı bırakmaz.
    #[test]
    fn a_tap_never_writes_to_another_computer_and_a_failed_add_leaves_no_home() {
        let store = Store::open_in_memory().unwrap();
        paired_only(&store, None);
        let u = uid();
        mirror(&store, LIST, &[("ytvideo0001", &u)]);
        let other = "33333333-3333-4333-8333-333333333333";
        store
            .lan_host_put(&flowy_store::LanHostRecord {
                host_id: other.into(),
                label: "PC2".into(),
                address: "10.0.0.3".into(),
                port: 1,
                fingerprint: String::new(),
                device_id: "dev2".into(),
                paired_at: 0,
                active_snapshot: None,
                catalog_revision: 0,
                refreshed_at: None,
                stale: false,
            })
            .unwrap();
        connected(&store, other); // PC2 became the most recent after the picker was drawn
        let track = yt("ytvideo0002");
        // The row belongs to HOST: the add goes to HOST, never to the newer PC2.
        // Listing a list HOST's mirror lacks is refused outright.
        assert!(add_to_playlist(&store, other, LIST, std::slice::from_ref(&track)).is_err());
        assert!(home_host(&store).is_none());
        // D1: a phone-local file cannot be written: no home is created.
        let local = Track {
            provider: "local".into(),
            ..yt("x")
        };
        assert!(add_to_playlist(&store, HOST, LIST, &[local]).is_err());
        assert!(home_host(&store).is_none());
        add_to_playlist(&store, HOST, LIST, std::slice::from_ref(&track)).unwrap();
        assert_eq!(home_host(&store).as_deref(), Some(HOST));
        assert!(store.lan_outbox_list(other).unwrap().is_empty());
        // With HOST the home, a row of another computer is refused.
        assert!(add_to_playlist(&store, other, LIST, std::slice::from_ref(&track)).is_err());
    }

    /// O2: bekleyen işi olan kanıtlanmamış hesap el değiştirmez ve işleri taşınmaz; kullanıcı
    /// açıkça silince başka bilgisayar devralabilir (tek işlemde).
    #[test]
    fn unsent_ops_stay_bound_until_the_owner_discards_them() {
        let store = account();
        let u = uid();
        mirror(&store, LIST, &[("ytvideo0001", &u)]);
        store
            .lan_outbox_enqueue(
                HOST,
                vec![LibraryOp::LikeSet {
                    track: OpTrack::Ytmusic {
                        id: "ytvideo0003".into(),
                        title: "t".into(),
                        artists: vec![],
                        album: None,
                        duration_ms: None,
                    },
                }],
            )
            .unwrap()
            .unwrap();
        let other = "33333333-3333-4333-8333-333333333333";
        store
            .lan_host_put(&flowy_store::LanHostRecord {
                host_id: other.into(),
                label: "PC2".into(),
                address: "10.0.0.3".into(),
                port: 1,
                fingerprint: String::new(),
                device_id: "dev2".into(),
                paired_at: 0,
                active_snapshot: None,
                catalog_revision: 0,
                refreshed_at: None,
                stale: false,
            })
            .unwrap();
        assert!(store.lan_outbox_stranded(HOST));
        assert!(!store.lan_set_account_home_if_unproven(other, HOST).unwrap());
        assert_eq!(home_host(&store).as_deref(), Some(HOST));
        assert_eq!(store.lan_outbox_list(HOST).unwrap().len(), 1);
        assert_eq!(store.lan_outbox_discard_unsent(HOST).unwrap(), 1);
        assert!(!store.lan_outbox_stranded(HOST));
        assert!(store.lan_set_account_home_if_unproven(other, HOST).unwrap());
        assert_eq!(home_host(&store).as_deref(), Some(other));
    }

    /// Hesap bağlı ama bilgisayar liste düzenlemeyi bilmiyorsa: gri + "güncelle" ipucu.
    #[test]
    fn picker_greys_lists_when_computer_is_known_to_be_too_old() {
        let store = account();
        let u = uid();
        mirror(&store, LIST, &[("ytvideo0001", &u)]);
        store.lan_host_caps_put(HOST, &["other".to_string()]);
        let p = account_pick(&store, &[yt("ytvideo0002")]);
        assert_eq!(p.rows.len(), 1);
        assert!(!p.rows[0].enabled);
        assert!(!p.hint.is_empty());
    }
}
