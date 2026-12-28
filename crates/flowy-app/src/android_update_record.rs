//! Android güncelleyicinin kalıcı kaydı: süreç ölse de durumun tek gerçek kaynağı.
//!
//! Tek bir kayıt (`state`, sunulan sürüm/etiket, "izin verilince sürdür" bayrağı, etkin kurulum
//! oturumu, zaman damgası) `Store`'da JSON olarak durur. Tüm geçişler burada, saf ve test
//! edilebilir yöntemlerdir; `android_update` yalnız bunları çağırıp kaydeder. Ağ denetimi
//! aralığı (`android.update.last_check`) ve "Sonra" susturması ayrıdır: teklifin kalıcılığı
//! günlük denetim aralığına bağlı değildir.

use serde::{Deserialize, Serialize};

/// Kaydın `Store` anahtarı.
pub const KEY_RECORD: &str = "android.update.record";

/// Güncelleme akışının kalıcı evresi.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
pub enum RecState {
    /// Bekleyen bir şey yok.
    #[default]
    Idle,
    /// Bir sürüm sunuldu (indirme başlamadı ya da vazgeçildi).
    Offered,
    /// "Bilinmeyen kaynak" izni bekleniyor.
    Permission,
    /// Kurulum oturumu açıldı; sonuç bekleniyor.
    Installing,
}

/// Kurulum oturumu sonucunun kayda etkisi.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Verdict {
    /// Etkin oturuma ait değil: yok sayılır (eski oturumdan gecikmiş bildirim).
    Stale,
    /// Onay bekleniyor.
    Pending,
    /// Kuruldu.
    Success,
    /// Başarısız (kayıt teklife döner, yeniden denenebilir).
    Failure,
}

/// Açılışta kaydın uzlaştırılma sonucu.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Restored {
    /// Yapılacak bir şey yok.
    Nothing,
    /// Sunulan sürüm zaten kurulu: kayıt temizlendi.
    Installed,
    /// Kurulum oturumunun sonucu kayboldu (süreç öldü): teklife dönüldü, yeniden denenebilir.
    Lost,
}

/// Kalıcı güncelleme kaydı.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Default)]
pub struct Record {
    /// Evre.
    pub state: RecState,
    /// Sunulan sürüm (boş: teklif yok).
    pub version: String,
    /// Sunulan sürümün sürüm etiketi.
    pub tag: String,
    /// Kullanıcı izin ekranına gitti; izin verilince akış sürsün.
    pub resume: bool,
    /// Etkin kurulum oturumunun kimliği (0: yok).
    pub session: i32,
    /// Son değişiklik (unix saniye).
    pub updated: u64,
}

/// `X.Y.Z` ile `X.Y.Z-android.1` aynı sürümdür: geçiş sürümünün etiketi eski, içindeki
/// uygulamanın adı yeni biçimdedir.
pub(crate) fn same_version(a: &str, b: &str) -> bool {
    use flowy_update::android::AndroidVersion;
    match (AndroidVersion::parse(a), AndroidVersion::parse(b)) {
        (Some(a), Some(b)) => a == b,
        _ => a == b,
    }
}

impl Record {
    /// Bozuk ya da eksik JSON varsayılana döner (kayıt güvenlik sınırı değildir).
    pub fn parse(json: Option<&str>) -> Self {
        json.and_then(|j| serde_json::from_str(j).ok())
            .unwrap_or_default()
    }

    /// Kayıt metni.
    pub fn to_json(&self) -> String {
        serde_json::to_string(self).unwrap_or_default()
    }

    /// Kayıtlı bir teklif var mı.
    pub fn has_offer(&self) -> bool {
        !self.version.is_empty()
    }

    /// Bir sürüm sunuldu. Farklı sürüm öncekinin yerini alır: bayrak ve oturum sıfırlanır.
    pub fn offer(&mut self, version: &str, tag: &str, now: u64) {
        if !same_version(&self.version, version) {
            self.resume = false;
            self.session = 0;
            self.state = RecState::Offered;
        } else if self.state == RecState::Idle {
            self.state = RecState::Offered;
        }
        self.version = version.to_owned();
        self.tag = tag.to_owned();
        self.updated = now;
    }

    /// İzin bekleniyor; kullanıcı henüz ayarlara gitmedi.
    pub fn await_permission(&mut self, now: u64) {
        self.state = RecState::Permission;
        self.resume = false;
        self.updated = now;
    }

    /// Kullanıcı ayarlar ekranına gitti: izin verilince (süreç ölse bile) akış sürer.
    pub fn open_settings(&mut self, now: u64) {
        self.state = RecState::Permission;
        self.resume = true;
        self.updated = now;
    }

    /// İndirme başladı: izin akışı bitti, sürdürme bayrağı gerekmez.
    pub fn begin_download(&mut self, now: u64) {
        self.state = RecState::Offered;
        self.resume = false;
        self.updated = now;
    }

    /// İptal, "Sonra", şeridi kapatma ya da vazgeçme: bayrak ve oturum silinir, teklif kalır.
    pub fn abandon(&mut self, now: u64) {
        self.resume = false;
        self.session = 0;
        self.state = if self.has_offer() {
            RecState::Offered
        } else {
            RecState::Idle
        };
        self.updated = now;
    }

    /// Kurulum oturumu açıldı.
    pub fn start_install(&mut self, session: i32, now: u64) {
        self.state = RecState::Installing;
        self.session = session;
        self.resume = false;
        self.updated = now;
    }

    /// Güncel: teklif ve her şey silinir.
    pub fn clear(&mut self, now: u64) {
        *self = Self {
            updated: now,
            ..Self::default()
        };
    }

    /// Oturum sonucu. `pending`: onay bekleniyor; `success`: kuruldu; diğerleri başarısızlık.
    /// Etkin oturum dışındaki (eski) sonuçlar `Stale` döner ve kaydı değiştirmez.
    pub fn on_result(&mut self, session: i32, pending: bool, success: bool, now: u64) -> Verdict {
        if self.state != RecState::Installing || self.session != session {
            return Verdict::Stale;
        }
        self.updated = now;
        if pending {
            return Verdict::Pending;
        }
        if success {
            self.clear(now);
            return Verdict::Success;
        }
        self.session = 0;
        self.resume = false;
        self.state = RecState::Offered;
        Verdict::Failure
    }

    /// Açılış uzlaştırması: kurulu sürüm teklife eşitse kayıt silinir; yarım kalan kurulum
    /// oturumu (sonucu süreçle birlikte kayboldu) teklife döner.
    pub fn restore(&mut self, installed: &str, now: u64) -> Restored {
        if self.has_offer() && same_version(&self.version, installed) {
            self.clear(now);
            return Restored::Installed;
        }
        if self.state == RecState::Installing {
            self.session = 0;
            self.resume = false;
            self.state = if self.has_offer() {
                RecState::Offered
            } else {
                RecState::Idle
            };
            self.updated = now;
            return Restored::Lost;
        }
        Restored::Nothing
    }

    /// İzin artık verildiyse ve kullanıcı ayarlara gitmişti: akış kaldığı yerden sürsün.
    pub fn should_resume(&self, version: &str, can_install: bool) -> bool {
        self.resume
            && self.state == RecState::Permission
            && same_version(&self.version, version)
            && can_install
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn offered() -> Record {
        let mut r = Record::default();
        r.offer("0.4.1-android.3", "v0.4.1-android.3", 10);
        r
    }

    #[test]
    fn json_round_trip_and_garbage_falls_back() {
        let mut r = offered();
        r.open_settings(11);
        assert_eq!(Record::parse(Some(&r.to_json())), r);
        assert_eq!(Record::parse(Some("{bozuk")), Record::default());
        assert_eq!(Record::parse(None), Record::default());
    }

    #[test]
    fn offer_survives_independently_of_the_check_interval() {
        // Kayıt yalnız teklife bağlıdır: yeniden başlatmada teklif var görünür.
        let r = Record::parse(Some(&offered().to_json()));
        assert!(r.has_offer());
        assert_eq!(r.state, RecState::Offered);
    }

    #[test]
    fn permission_resume_survives_the_shared_tag_replacing_the_legacy_tag() {
        let mut r = Record::default();
        r.offer("0.5.12-android.1", "v0.5.12-android.1", 10);
        r.open_settings(11);
        let mut r = Record::parse(Some(&r.to_json()));
        assert!(r.should_resume("0.5.12", true));
        r.offer("0.5.12", "v0.5.12", 12);
        assert!(r.should_resume("0.5.12-android.1", true));
        assert!(!r.should_resume("0.5.12-android.2", true));
    }

    #[test]
    fn permission_resume_flag_follows_the_user() {
        let mut r = offered();
        r.await_permission(11);
        assert!(!r.should_resume("0.4.1-android.3", true));
        r.open_settings(12);
        assert!(r.should_resume("0.4.1-android.3", true));
        assert!(!r.should_resume("0.4.1-android.3", false));
        assert!(!r.should_resume("0.4.1-android.4", true));
    }

    #[test]
    fn cancel_dismiss_and_a_newer_offer_clear_the_resume_flag() {
        let mut r = offered();
        r.open_settings(12);
        r.abandon(13);
        assert!(!r.resume && r.state == RecState::Offered);
        assert!(!r.should_resume("0.4.1-android.3", true));

        let mut r = offered();
        r.open_settings(12);
        r.offer("0.4.1-android.4", "v0.4.1-android.4", 14);
        assert!(!r.resume);
        assert_eq!(r.version, "0.4.1-android.4");
        // Aynı sürümün yeniden sunulması bayrağı bozmaz.
        let mut r = offered();
        r.open_settings(12);
        r.offer("0.4.1-android.3", "v0.4.1-android.3", 15);
        assert!(r.resume);
    }

    #[test]
    fn beginning_the_download_ends_the_permission_flow() {
        let mut r = offered();
        r.open_settings(12);
        r.begin_download(13);
        assert!(!r.resume);
        assert_eq!(r.state, RecState::Offered);
    }

    #[test]
    fn stale_session_results_never_overwrite_the_active_one() {
        let mut r = offered();
        r.start_install(7, 20);
        // İlk oturumdan gecikmiş başarısızlık, yeni oturumu (8) ezmez.
        r.start_install(8, 21);
        assert_eq!(r.on_result(7, false, false, 22), Verdict::Stale);
        assert_eq!(r.state, RecState::Installing);
        assert_eq!(r.session, 8);
        assert_eq!(r.on_result(8, true, false, 23), Verdict::Pending);
        assert_eq!(r.on_result(8, false, false, 24), Verdict::Failure);
        assert_eq!(r.state, RecState::Offered);
        assert_eq!(r.session, 0);
        // Oturum bittikten sonra gelen her sonuç eskidir.
        assert_eq!(r.on_result(8, false, true, 25), Verdict::Stale);
    }

    #[test]
    fn success_clears_the_record() {
        let mut r = offered();
        r.start_install(9, 20);
        assert_eq!(r.on_result(9, false, true, 21), Verdict::Success);
        assert!(!r.has_offer());
        assert_eq!(r.state, RecState::Idle);
    }

    #[test]
    fn restore_reconciles_after_process_death() {
        let mut r = offered();
        r.start_install(9, 20);
        // Süreç öldü, kurulum onayı kayboldu: teklife dönülür (yeniden denenebilir).
        assert_eq!(r.restore("0.4.1-android.2", 30), Restored::Lost);
        assert_eq!(r.state, RecState::Offered);
        assert_eq!(r.session, 0);
        assert!(r.has_offer());
        // Teklifin sürümü zaten kuruluysa kayıt silinir.
        let mut r = offered();
        assert_eq!(r.restore("0.4.1-android.3", 31), Restored::Installed);
        assert!(!r.has_offer());
        // Geçiş sürümü eski etiketle sunuldu, kurulan uygulama yeni biçimde ad taşıyor.
        let mut r = Record::default();
        r.offer("0.5.11-android.1", "v0.5.11-android.1", 10);
        r.start_install(9, 20);
        assert_eq!(r.restore("0.5.11", 31), Restored::Installed);
        assert!(!r.has_offer());
        // İzin beklerken ölen süreçte bayrak korunur.
        let mut r = offered();
        r.open_settings(12);
        assert_eq!(r.restore("0.4.1-android.2", 32), Restored::Nothing);
        assert!(r.resume);
    }

    #[test]
    fn up_to_date_clears_everything() {
        let mut r = offered();
        r.open_settings(12);
        r.clear(40);
        assert_eq!(
            r,
            Record {
                updated: 40,
                ..Record::default()
            }
        );
    }
}
