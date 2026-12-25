//! Telefondan ortak hesabı (bilgisayar) düzenleme: beğeni, listeye ekleme ve listeden çıkarma.
//!
//! Telefon ortak hesap bilgisayarının (`account_home`) aynasını gösterir; değişiklikler önce
//! kalıcı giden kutusuna yazılır (ekranda hemen görünür), sonra `lan_live` döngüsü bilgisayara
//! yollar. Bu modül yalnız karar ve dönüşüm yapar; ağ işi `flowy_lan` alıcısındadır.

use flowy_plugin_api::Track;
use flowy_store::{
    EnqueueError, LibraryOp, LikeOutcome, OpEntryAdd, OpTrack, OpTrackKey, OutboxSummary,
    PhoneHost, Store, split_lan_track_id,
};

use crate::i18n::{t, tf, tn};

/// TEK platform denetimi: kalp ortak hesaba yalnız telefonda bağlanır. Masaüstü, başka bir
/// bilgisayara düzenleme izniyle bağlansa da kendi beğenisini değiştirir (çekirdeğin
/// `ToggleLike` komutu) ve o bilgisayara beğeni yazmaz.
pub fn likes_use_account() -> bool {
    cfg!(target_os = "android")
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

/// Eşleşmiş bilgisayarlar, bu şarkı açısından.
fn phone_hosts(store: &Store, track: &Track) -> Vec<PhoneHost> {
    store
        .lan_hosts()
        .unwrap_or_default()
        .into_iter()
        .map(|h| PhoneHost {
            takes_ops: ops_supported(store, &h.host_id),
            song: op_track(&h.host_id, track),
            host_id: h.host_id,
        })
        .collect()
}

/// Bir kalp isteğinin telefondaki sonucu.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct PhoneLike {
    /// Telefonun kendi beğenisi değişti (çekirdek yeniden okumalı).
    pub local_changed: bool,
    pub message: Option<String>,
}

/// Telefonda bir şarkıyı `want` durumuna getirir. Karar ve bütün yazımlar (giden kutusu,
/// telefonun kendi beğenisi) depoda TEK işlemdedir ([`Store::phone_set_like`]): bilgisayar o anda
/// unutulsa ya da hesap değişse de istek kaybolmaz. Depo iş parçacığında çağrılır; istekler
/// orada sırayla işlendiği için art arda dokunuşların sonuncusu geçerli olur.
pub fn like_on_phone(store: &Store, track: &Track, want: bool) -> PhoneLike {
    let outcome = match store.phone_set_like(track, want, &phone_hosts(store, track)) {
        Ok(o) => o,
        Err(e) => {
            crate::warn(format!("beğeni yazılamadı: {e:#}"));
            return PhoneLike {
                local_changed: false,
                message: Some(t("Değişiklik kaydedilemedi").to_string()),
            };
        }
    };
    let message = match outcome {
        LikeOutcome::Refused(e) => Some(enqueue_message(&e)),
        LikeOutcome::OtherComputer => Some(
            t("Bu beğeni bilgisayardan geliyor; kaldırmak için bilgisayarda kaldır").to_string(),
        ),
        LikeOutcome::Account | LikeOutcome::AccountAndLocal => {
            crate::lan_live::kick();
            None
        }
        LikeOutcome::Local | LikeOutcome::Unchanged => None,
    };
    PhoneLike {
        local_changed: outcome.local_changed(),
        message,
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
pub fn host_may_edit_lists(store: &Store, host: &str) -> bool {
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

/// Daha önce bağlanılmış bilgisayarlardan en son bağlananı; kitaplık işlemlerini bilen bir
/// bilgisayar, daha yeni bağlanmış ama bilmeyen bir eskisinin gölgesinde kalmaz.
fn latest_host(store: &Store) -> Option<String> {
    store
        .lan_hosts()
        .unwrap_or_default()
        .into_iter()
        .filter_map(|h| {
            h.refreshed_at
                .map(|r| (ops_supported(store, &h.host_id), r, h.host_id))
        })
        .max()
        .map(|(_, _, id)| id)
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

/// Satır etiketi: tek ortak kitaplık gibi yalnız liste adı. Bilgisayarın adı yalnız aynı adlı bir
/// liste BAŞKA bir bilgisayarda da varsa eklenir (`all`: seçicinin bütün satırları).
pub fn row_label_in(r: &AccountPickRow, all: &[AccountPickRow]) -> String {
    let clash = all.iter().any(|o| {
        o.host_id != r.host_id && !o.id.is_empty() && o.name.to_lowercase() == r.name.to_lowercase()
    });
    if clash {
        tf(
            "{name} ({host})",
            &[("name", &r.name), ("host", &r.host_label)],
        )
    } else {
        r.name.clone()
    }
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

/// Her şarkı hesabın `playlist_id` listesinde mi (bekleyen değişiklikler dahil). `None`: şarkı
/// bu bilgisayarın listesine yazılamaz (telefonun kendi dosyası).
pub fn songs_in_list(
    store: &Store,
    host: &str,
    playlist_id: &str,
    tracks: &[Track],
) -> Vec<Option<bool>> {
    let have: Vec<OpTrackKey> = store
        .lan_effective_entries(host, playlist_id, usize::MAX)
        .unwrap_or_default()
        .iter()
        .filter_map(|e| entry_key(&e.json))
        .collect();
    tracks
        .iter()
        .map(|t| op_key(host, t).map(|k| have.contains(&k)))
        .collect()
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

/// Şarkıyı hesap listesinden çıkarır (kaydet sayfasında işaretli satıra dokunmak): listede şarkının
/// kaç kopyası varsa hepsi, yerel listelerdeki gibi. Her kopya kendi giriş kimliğiyle çıkarılır,
/// yeniden sıralanmış bir listede başka şarkıya dokunulmaz. Henüz gönderilmemiş bir ekleme giden
/// kutusunda silinir (bilgisayara hiçbir şey gitmez); gönderilmiş ya da yanıtsız eklemenin ardına
/// çıkarma sıraya girer. Çıkarılan kopya sayısı döner.
pub fn remove_song(
    store: &Store,
    host: &str,
    playlist_id: &str,
    track: &Track,
) -> Result<usize, String> {
    require_writable(playlist_id)?;
    // Ekleme ile aynı kural: ortak hesap henüz bağlanmamışsa (ama bilgisayar tanınıyorsa) bu
    // bilgisayar ilk kuyruk yazımıyla geçici ev olur; yoksa ekleme çalışıp çıkarma reddedilirdi.
    provisional_check(store, host)?;
    let key = op_key(host, track).ok_or_else(row_changed)?;
    let entries = store
        .lan_mirror_playlist_entries_effective(host, playlist_id)
        .map_err(|e| format!("{e:#}"))?;
    let copies: Vec<&flowy_store::EffectiveEntry> = entries
        .iter()
        .filter(|e| entry_key(&e.json).as_ref() == Some(&key))
        .collect();
    let uids: Vec<String> = copies.iter().filter_map(|e| e.uid.clone()).collect();
    // Kimliği olmayan bir kopya kimliksiz çıkarılamaz: yarım çıkarma yerine hiçbiri.
    if uids.is_empty() || uids.len() != copies.len() {
        return Err(row_changed());
    }
    let ops: Vec<LibraryOp> = uids
        .iter()
        .map(|uid| LibraryOp::EntryRemove {
            playlist_id: playlist_id.to_string(),
            entry_uid: uid.clone(),
            track_hint: Some(key.clone()),
        })
        .collect();
    match enqueue_with_home(store, host, ops) {
        Ok(Ok(_)) => {
            crate::lan_live::kick();
            Ok(uids.len())
        }
        Ok(Err(e)) => Err(enqueue_message(&e)),
        Err(e) => {
            crate::warn(format!("değişiklik kuyruğa yazılamadı: {e:#}"));
            Err(t("Değişiklik kaydedilemedi").to_string())
        }
    }
}

/// Kaydet sayfasında bilgisayar listesi satırına dokunmanın sonucu.
#[derive(Debug, PartialEq, Eq)]
pub enum AccountToggle {
    Added,
    Removed(usize),
}

/// Kaydet sayfasının satır işlemi: işaretsiz satır şarkıyı ekler, işaretli satır çıkarır
/// (yerel listelerle aynı). İkisi de kalıcı giden kutusuna yazılır; bilgisayar ulaşılamazken ya
/// da düzenleme kapalıyken değişiklik bekler.
pub fn toggle_song(
    store: &Store,
    item: &AccountPickRow,
    track: &Track,
) -> Result<AccountToggle, String> {
    if item.contains {
        remove_song(store, &item.host_id, &item.id, track).map(AccountToggle::Removed)
    } else {
        add_to_playlist(store, &item.host_id, &item.id, std::slice::from_ref(track))
            .map(|_| AccountToggle::Added)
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
        account_with(true)
    }

    /// `home`: ortak hesap bilgisayarı bağlı mı (değilse bilgisayar yine de tanınıyor).
    fn account_with(home: bool) -> Store {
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
                refreshed_at: if home { None } else { Some(1) },
                stale: false,
            })
            .unwrap();
        if home {
            store.lan_set_account_home(HOST).unwrap();
        }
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
        assert_eq!(row_label_in(&before.rows[0], &before.rows), "Liste");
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

    fn set(store: &Store, track: &Track, want: bool) -> LikeOutcome {
        store
            .phone_set_like(track, want, &phone_hosts(store, track))
            .unwrap()
    }

    fn tap(store: &Store, track: &Track) -> LikeOutcome {
        let shown = store
            .phone_heart(track, &phone_hosts(store, track))
            .unwrap();
        set(store, track, !shown)
    }

    /// (telefonun kendi beğenisi, bir bilgisayarın gösterdiği beğeni)
    fn stored_hearts(store: &Store, track: &Track) -> (bool, bool) {
        (
            store.is_liked(&track.provider, &track.id).unwrap(),
            store.lan_hosts().unwrap().iter().any(|h| {
                op_track(&h.host_id, track)
                    .is_some_and(|o| store.lan_effective_has_like(&h.host_id, &o.key()))
            }),
        )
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
    /// yazılamıyorsa yerel kalır.
    #[test]
    fn a_phone_like_goes_to_the_paired_computers_outbox_only() {
        let track = yt("ytvideo0002");
        let none = Store::open_in_memory().unwrap();
        assert_eq!(tap(&none, &track), LikeOutcome::Local);
        let store = Store::open_in_memory().unwrap();
        paired_only(&store, Some(1));
        connected(&store, HOST);
        // A phone-local file is not writable: local, no home left behind.
        let file = Track {
            provider: "local".into(),
            ..yt("x")
        };
        assert_eq!(tap(&store, &file), LikeOutcome::Local);
        // Removing a like that exists only on the phone queues nothing and ties no home.
        store.like(&track).unwrap();
        assert_eq!(tap(&store, &track), LikeOutcome::Local);
        store.unlike("ytmusic", &track.id).unwrap();
        assert!(home_host(&store).is_none());

        assert_eq!(tap(&store, &track), LikeOutcome::Account);
        assert_eq!(home_host(&store).as_deref(), Some(HOST));
        assert_eq!(op_kinds(&store), ["like_set"]);
        assert!(!store.is_liked("ytmusic", &track.id).unwrap());
        assert_eq!(stored_hearts(&store, &track), (false, true));
        // The unlike before anything left the phone folds the like away.
        assert_eq!(tap(&store, &track), LikeOutcome::Account);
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
        assert_eq!(tap(&store, &track), LikeOutcome::Local);
        assert!(add_to_playlist(&store, HOST, LIST, std::slice::from_ref(&track)).is_err());
        let pick = account_pick(&store, std::slice::from_ref(&track));
        assert!(!pick.rows[0].enabled && !pick.hint.is_empty());
        assert!(home_host(&store).is_none());
        // One an older build chose anyway, before it ever answered as the account.
        store.lan_set_account_home(HOST).unwrap();
        assert_eq!(tap(&store, &track), LikeOutcome::Local);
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
        assert_eq!(set(&store, &track, true), LikeOutcome::Account);
        assert_eq!(set(&store, &track, true), LikeOutcome::Unchanged);
        assert_eq!(op_kinds(&store), ["like_set"]);
        // The request that left is still the like: a repeat does not undo it either.
        store.lan_outbox_take_batch(HOST, 50, 1 << 20).unwrap();
        assert_eq!(set(&store, &track, true), LikeOutcome::Unchanged);
        assert_eq!(set(&store, &track, false), LikeOutcome::Account);
        assert_eq!(set(&store, &track, false), LikeOutcome::Unchanged);
        assert_eq!(op_kinds(&store), ["like_set", "like_unset"]);
        // The phone's own like counts, with or without a computer.
        let own = yt("ytvideo0003");
        store.like(&own).unwrap();
        assert_eq!(set(&store, &own, true), LikeOutcome::Unchanged);
        let alone = Store::open_in_memory().unwrap();
        alone.like(&own).unwrap();
        assert_eq!(set(&alone, &own, true), LikeOutcome::Unchanged);
        assert_eq!(set(&alone, &own, false), LikeOutcome::Local);
    }

    /// Y-1: masaüstü yapısında kalp hiçbir koşulda ortak hesap yoluna girmez (düzenleme izniyle
    /// bağlanılmış bir bilgisayar olsa da). Kalbin iki çağıranı da yalnız bu denetime bakar.
    #[test]
    fn a_desktop_never_likes_through_another_computers_account() {
        assert_eq!(likes_use_account(), cfg!(target_os = "android"));
        for file in [
            include_str!("bridge.rs"),
            include_str!("pages/controller.rs"),
        ] {
            assert_eq!(file.matches("likes_use_account()").count(), 1);
            assert!(!file.contains("phone_set_like"));
        }
    }

    /// Dolu kalbe dokunmak bilgisayardaki beğeniyi telefondan kaldırır.
    #[test]
    fn a_like_the_computer_shows_is_removed_there() {
        let track = yt("ytvideo0002");
        let phone = account();
        let snap = phone.lan_mirror_begin(HOST).unwrap();
        phone
            .lan_mirror_put_like(HOST, snap, 0, &entry(&track.id))
            .unwrap();
        phone.lan_mirror_activate(HOST, snap, 1, "dev").unwrap();
        assert_eq!(tap(&phone, &track), LikeOutcome::Account);
        assert_eq!(op_kinds(&phone), ["like_unset"]);
    }

    /// D-2: daha yeni bağlanılmış ama işlemleri bilmeyen bir bilgisayar, bilen ötekini
    /// gölgelemez.
    #[test]
    fn an_old_computer_does_not_hide_the_one_that_takes_edits() {
        let store = Store::open_in_memory().unwrap();
        paired_only(&store, None);
        connected(&store, HOST);
        let mut old = store.lan_host(HOST).unwrap().unwrap();
        // (read in the same second or later, and first by id on a tie)
        old.host_id = "33333333-3333-4333-8333-333333333333".into();
        store.lan_host_put(&old).unwrap();
        connected(&store, &old.host_id);
        assert_eq!(latest_host(&store).as_deref(), Some(HOST));
        assert_eq!(tap(&store, &yt("ytvideo0002")), LikeOutcome::Account);
        assert_eq!(home_host(&store).as_deref(), Some(HOST));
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

    // ----- kaydet sayfasından çıkarma (işaretli satıra dokunma) -----

    fn effective_uids(store: &Store) -> Vec<(String, Option<String>)> {
        store
            .lan_mirror_playlist_entries_effective(HOST, LIST)
            .unwrap()
            .into_iter()
            .map(|e| (entry_key_id(&e.json), e.uid))
            .collect()
    }

    fn entry_key_id(json: &str) -> String {
        match entry_key(json) {
            Some(OpTrackKey::Ytmusic { id }) => id,
            _ => String::new(),
        }
    }

    fn row_for(store: &Store, track: &Track) -> AccountPickRow {
        account_pick(store, std::slice::from_ref(track))
            .rows
            .into_iter()
            .find(|r| r.id == LIST)
            .unwrap()
    }

    #[test]
    fn a_ticked_song_that_the_computer_already_has_is_removed_by_its_uid() {
        let store = account();
        let (a, b) = (uid(), uid());
        mirror(&store, LIST, &[("ytvideo0001", &a), ("ytvideo0002", &b)]);
        let track = yt("ytvideo0001");
        let row = row_for(&store, &track);
        assert!(row.contains);
        assert_eq!(
            toggle_song(&store, &row, &track),
            Ok(AccountToggle::Removed(1))
        );
        assert_eq!(removed_uids(&store), vec![a]);
        let left = effective_uids(&store);
        assert_eq!(left.len(), 1);
        assert_eq!(left[0].0, "ytvideo0002");
        assert!(!row_for(&store, &track).contains);
    }

    #[test]
    fn an_add_still_waiting_on_the_phone_is_cancelled_and_nothing_is_sent() {
        let store = account();
        mirror(&store, LIST, &[("ytvideo0001", &uid())]);
        let track = yt("ytvideo0002");
        assert_eq!(
            add_to_playlist(&store, HOST, LIST, std::slice::from_ref(&track)),
            Ok(1)
        );
        let row = row_for(&store, &track);
        assert!(row.contains);
        assert_eq!(
            toggle_song(&store, &row, &track),
            Ok(AccountToggle::Removed(1))
        );
        assert!(
            store.lan_outbox_list(HOST).unwrap().is_empty(),
            "gönderilmemiş ekleme silinir, bilgisayara hiçbir şey gitmez"
        );
        assert_eq!(effective_uids(&store).len(), 1);
    }

    #[test]
    fn an_add_sent_but_unanswered_is_followed_by_a_removal() {
        let store = account();
        mirror(&store, LIST, &[("ytvideo0001", &uid())]);
        let track = yt("ytvideo0002");
        add_to_playlist(&store, HOST, LIST, std::slice::from_ref(&track)).unwrap();
        let sent = store.lan_outbox_take_batch(HOST, 10, 1 << 20).unwrap();
        assert_eq!(sent.len(), 1, "ekleme gönderildi, yanıt yok");
        let row = row_for(&store, &track);
        assert_eq!(
            toggle_song(&store, &row, &track),
            Ok(AccountToggle::Removed(1))
        );
        let kinds: Vec<String> = store
            .lan_outbox_list(HOST)
            .unwrap()
            .into_iter()
            .map(|o| o.kind)
            .collect();
        assert_eq!(kinds, ["entries_add", "entry_remove"]);
        assert_eq!(effective_uids(&store).len(), 1);
    }

    #[test]
    fn removal_waits_like_an_add_when_edits_are_off_or_the_computer_is_away() {
        let store = account();
        mirror(&store, LIST, &[("ytvideo0001", &uid())]);
        let track = yt("ytvideo0002");
        add_to_playlist(&store, HOST, LIST, std::slice::from_ref(&track)).unwrap();
        store.lan_outbox_pause(HOST, "edits_off").unwrap();
        let row = row_for(&store, &track);
        assert_eq!(
            toggle_song(&store, &row, &track),
            Ok(AccountToggle::Removed(1))
        );
        let ops = store.lan_outbox_list(HOST).unwrap();
        assert!(ops.iter().all(|o| o.state != "failed"));
        assert_eq!(effective_uids(&store).len(), 1, "ekranda şarkı yok");
    }

    #[test]
    fn rapid_add_remove_add_ends_with_exactly_one_copy_on_both_sides() {
        let store = account();
        mirror(&store, LIST, &[("ytvideo0001", &uid())]);
        let track = yt("ytvideo0002");
        for _ in 0..3 {
            add_to_playlist(&store, HOST, LIST, std::slice::from_ref(&track)).unwrap();
            let row = row_for(&store, &track);
            assert_eq!(
                toggle_song(&store, &row, &track),
                Ok(AccountToggle::Removed(1))
            );
        }
        add_to_playlist(&store, HOST, LIST, std::slice::from_ref(&track)).unwrap();
        let ops = store.lan_outbox_list(HOST).unwrap();
        assert_eq!(ops.len(), 1, "yalnız son ekleme kuyrukta");
        assert_eq!(ops[0].kind, "entries_add");
        let ids: Vec<String> = effective_uids(&store).into_iter().map(|e| e.0).collect();
        assert_eq!(ids, ["ytvideo0001", "ytvideo0002"]);
    }

    #[test]
    fn every_copy_of_the_song_goes_and_no_other_song_is_touched() {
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
        let track = yt("ytvideo0001");
        let row = row_for(&store, &track);
        assert_eq!(
            toggle_song(&store, &row, &track),
            Ok(AccountToggle::Removed(2))
        );
        let mut got = removed_uids(&store);
        got.sort();
        let mut want = vec![a1, a2];
        want.sort();
        assert_eq!(got, want);
        assert!(!removed_uids(&store).contains(&b));
    }

    #[test]
    fn a_song_that_is_not_there_or_has_no_uid_is_refused_and_nothing_is_written() {
        let store = account();
        mirror(&store, LIST, &[("ytvideo0001", &uid())]);
        assert_eq!(
            remove_song(&store, HOST, LIST, &yt("ytvideo0009")),
            Err(row_changed())
        );
        let snap = store.lan_mirror_begin(HOST).unwrap();
        store
            .lan_mirror_put_playlist(
                HOST,
                snap,
                &flowy_store::MirrorPlaylist {
                    playlist_id: LIST.into(),
                    name: "Liste".into(),
                    track_count: 1,
                },
            )
            .unwrap();
        store
            .lan_mirror_put_entry_uid(HOST, snap, LIST, 0, &entry("ytvideo0003"), None)
            .unwrap();
        store.lan_mirror_activate(HOST, snap, 2, "dev").unwrap();
        assert_eq!(
            remove_song(&store, HOST, LIST, &yt("ytvideo0003")),
            Err(row_changed())
        );
        assert!(store.lan_outbox_list(HOST).unwrap().is_empty());
        let other = "33333333-3333-4333-8333-333333333333";
        assert!(remove_song(&store, other, LIST, &yt("ytvideo0003")).is_err());
        assert!(remove_song(&store, HOST, "list-1", &yt("ytvideo0003")).is_err());
    }

    #[test]
    fn removing_works_like_adding_when_no_home_computer_is_set_yet() {
        let store = account_with(false);
        assert_eq!(home_host(&store), None);
        let u = uid();
        mirror(&store, LIST, &[("ytvideo0001", &u)]);
        assert_eq!(
            remove_song(&store, HOST, LIST, &yt("ytvideo0001")),
            Ok(1),
            "eklemeyle aynı kural: geçici ev kurulur, çıkarma reddedilmez"
        );
        assert_eq!(removed_uids(&store), vec![u]);
        // Tanınmayan bilgisayar yine reddedilir.
        let store = Store::open_in_memory().unwrap();
        assert!(remove_song(&store, HOST, LIST, &yt("ytvideo0001")).is_err());
    }

    /// The add sheet marks what the list holds with the queued edits applied, and offers no
    /// song the computer's list cannot take.
    #[test]
    fn the_add_sheet_sees_queued_edits_of_a_computer_list() {
        let store = account();
        let (a, b) = (yt("aaaaaaaaaaa"), yt("bbbbbbbbbbb"));
        let file = Track {
            provider: "local".into(),
            ..yt("dosya")
        };
        mirror(&store, LIST, &[("aaaaaaaaaaa", &uid())]);
        let ask = |s: &Store| songs_in_list(s, HOST, LIST, &[a.clone(), b.clone(), file.clone()]);
        assert_eq!(ask(&store), [Some(true), Some(false), None]);
        add_to_playlist(&store, HOST, LIST, std::slice::from_ref(&b)).unwrap();
        remove_song(&store, HOST, LIST, &a).unwrap();
        assert_eq!(ask(&store), [Some(false), Some(true), None]);
        remove_song(&store, HOST, LIST, &b).unwrap();
        assert_eq!(ask(&store), [Some(false), Some(false), None]);
    }

    fn pick_row(host: &str, label: &str, name: &str) -> AccountPickRow {
        AccountPickRow {
            host_id: host.into(),
            host_label: label.into(),
            id: LIST.into(),
            name: name.into(),
            count: 1,
            contains: false,
            enabled: true,
        }
    }

    #[test]
    fn one_computer_is_one_library_so_labels_drop_its_name() {
        let rows = vec![pick_row(HOST, "PC", "16."), pick_row(HOST, "PC", "Yol")];
        assert_eq!(row_label_in(&rows[0], &rows), "16.");
        assert_eq!(row_label_in(&rows[1], &rows), "Yol");
    }

    #[test]
    fn the_computer_name_returns_only_when_two_computers_offer_the_same_list_name() {
        let other = "33333333-3333-4333-8333-333333333333";
        let rows = vec![
            pick_row(HOST, "PC", "Yol"),
            pick_row(other, "Laptop", "yol"),
            pick_row(HOST, "PC", "Sabah"),
        ];
        assert_eq!(row_label_in(&rows[0], &rows), "Yol (PC)");
        assert_eq!(row_label_in(&rows[1], &rows), "yol (Laptop)");
        assert_eq!(row_label_in(&rows[2], &rows), "Sabah");
    }
}
