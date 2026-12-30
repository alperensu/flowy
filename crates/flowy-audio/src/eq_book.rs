//! Kullanıcının adlı ekolayzer ayarları ve aygıta göre ekolayzer eğrileri (saf mantık; kayıt
//! çekirdektedir).

use std::collections::BTreeMap;

use serde::{Deserialize, Serialize};

use crate::eq::{EQ_BANDS, EQ_PRESETS, EqParams, EqSettings};
use crate::parametric::ParametricParams;

/// Kullanıcının saklayabileceği en çok ayar.
pub const MAX_USER_PRESETS: usize = 30;
/// Ad uzunluğu üst sınırı (karakter).
pub const MAX_PRESET_NAME_CHARS: usize = 40;
/// Kullanıcı ayarlarının `EqSettings::preset` kimliği öneki.
pub const USER_PRESET_PREFIX: &str = "user:";
/// Aygıt başına eğri tutulan en çok aygıt (eskiler atılır).
pub const MAX_DEVICE_EQS: usize = 40;
/// Sistem varsayılan çıkışının anahtarı.
pub const DEFAULT_DEVICE_KEY: &str = "default";

/// Kullanıcının adlı ekolayzer ayarı.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct UserEqPreset {
    /// Kalıcı kimlik: `u1`, `u2`, … (`EqSettings::preset` içinde `user:` önekiyle).
    pub id: String,
    pub name: String,
    pub preamp_db: f32,
    pub gains_db: [f32; EQ_BANDS],
}

impl Default for UserEqPreset {
    fn default() -> Self {
        UserEqPreset {
            id: String::new(),
            name: String::new(),
            preamp_db: 0.0,
            gains_db: [0.0; EQ_BANDS],
        }
    }
}

impl UserEqPreset {
    pub fn curve(&self) -> EqParams {
        EqParams {
            preamp_db: self.preamp_db,
            gains_db: self.gains_db,
        }
        .sanitized()
    }

    /// `EqSettings::preset` değeri.
    pub fn settings_id(&self) -> String {
        format!("{USER_PRESET_PREFIX}{}", self.id)
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PresetError {
    /// Boş ya da yalnız boşluk.
    EmptyName,
    /// Hazır ayarlardan biriyle ya da başka bir kayıtlı ayarla aynı ad.
    NameTaken,
    /// En çok `MAX_USER_PRESETS`.
    Full,
    NotFound,
}

/// Kullanıcı ayarları listesi (kayıt sırası korunur).
#[derive(Debug, Clone, PartialEq, Default, Serialize, Deserialize)]
#[serde(transparent)]
pub struct UserPresets(pub Vec<UserEqPreset>);

/// Adı temizler: ucu boşluksuz, denetim karaktersiz, en çok `MAX_PRESET_NAME_CHARS`.
pub fn clean_name(name: &str) -> Option<String> {
    let cleaned: String = name
        .chars()
        .filter(|c| !c.is_control())
        .take(MAX_PRESET_NAME_CHARS * 2)
        .collect();
    let cleaned: String = cleaned.trim().chars().take(MAX_PRESET_NAME_CHARS).collect();
    let cleaned = cleaned.trim().to_string();
    (!cleaned.is_empty()).then_some(cleaned)
}

fn same_name(a: &str, b: &str) -> bool {
    a.to_lowercase() == b.to_lowercase()
}

impl UserPresets {
    /// Dosyadan okunan listeyi temizler: sınırlar, geçersiz ya da yinelenen girişler atılır.
    pub fn sanitized(self) -> UserPresets {
        let mut out: Vec<UserEqPreset> = Vec::new();
        for mut p in self.0 {
            let Some(name) = clean_name(&p.name) else {
                continue;
            };
            let id_ok = p.id.len() <= 12
                && p.id.starts_with('u')
                && p.id.len() > 1
                && p.id[1..].chars().all(|c| c.is_ascii_digit());
            if !id_ok
                || out
                    .iter()
                    .any(|q| q.id == p.id || same_name(&q.name, &name))
            {
                continue;
            }
            if EQ_PRESETS.iter().any(|b| same_name(b.name, &name)) {
                continue;
            }
            let c = p.curve();
            p.name = name;
            p.preamp_db = c.preamp_db;
            p.gains_db = c.gains_db;
            out.push(p);
            if out.len() == MAX_USER_PRESETS {
                break;
            }
        }
        UserPresets(out)
    }

    pub fn find(&self, id: &str) -> Option<&UserEqPreset> {
        self.0.iter().find(|p| p.id == id)
    }

    /// `EqSettings::preset` değerine (`user:u3`) uyan ayar.
    pub fn find_by_settings_id(&self, settings_id: &str) -> Option<&UserEqPreset> {
        settings_id
            .strip_prefix(USER_PRESET_PREFIX)
            .and_then(|id| self.find(id))
    }

    pub fn position_by_settings_id(&self, settings_id: &str) -> Option<usize> {
        let id = settings_id.strip_prefix(USER_PRESET_PREFIX)?;
        self.0.iter().position(|p| p.id == id)
    }

    fn name_taken(&self, name: &str, except: Option<&str>) -> bool {
        EQ_PRESETS.iter().any(|b| same_name(b.name, name))
            || self
                .0
                .iter()
                .any(|p| Some(p.id.as_str()) != except && same_name(&p.name, name))
    }

    fn next_id(&self) -> String {
        let max = self
            .0
            .iter()
            .filter_map(|p| p.id.get(1..)?.parse::<u64>().ok())
            .max()
            .unwrap_or(0);
        format!("u{}", max + 1)
    }

    /// Eğriyi `name` adıyla kaydeder; aynı adlı kayıtlı ayar varsa üzerine yazılır. Yeni ya da
    /// güncellenen ayarın kimliği döner.
    pub fn save(&mut self, name: &str, curve: EqParams) -> Result<String, PresetError> {
        let name = clean_name(name).ok_or(PresetError::EmptyName)?;
        if EQ_PRESETS.iter().any(|b| same_name(b.name, &name)) {
            return Err(PresetError::NameTaken);
        }
        let curve = curve.sanitized();
        if let Some(existing) = self.0.iter_mut().find(|p| same_name(&p.name, &name)) {
            existing.preamp_db = curve.preamp_db;
            existing.gains_db = curve.gains_db;
            return Ok(existing.id.clone());
        }
        if self.0.len() >= MAX_USER_PRESETS {
            return Err(PresetError::Full);
        }
        let id = self.next_id();
        self.0.push(UserEqPreset {
            id: id.clone(),
            name,
            preamp_db: curve.preamp_db,
            gains_db: curve.gains_db,
        });
        Ok(id)
    }

    pub fn rename(&mut self, id: &str, name: &str) -> Result<(), PresetError> {
        let name = clean_name(name).ok_or(PresetError::EmptyName)?;
        if self.find(id).is_none() {
            return Err(PresetError::NotFound);
        }
        if self.name_taken(&name, Some(id)) {
            return Err(PresetError::NameTaken);
        }
        if let Some(p) = self.0.iter_mut().find(|p| p.id == id) {
            p.name = name;
        }
        Ok(())
    }

    pub fn delete(&mut self, id: &str) -> Result<(), PresetError> {
        let before = self.0.len();
        self.0.retain(|p| p.id != id);
        if self.0.len() == before {
            Err(PresetError::NotFound)
        } else {
            Ok(())
        }
    }
}

/// Aygıta göre ekolayzer: her çıkış aygıtının kendi eğrisi, aygıt değişince kendiliğinden
/// geçilir. Anahtar aygıt kimliği (`DEFAULT_DEVICE_KEY`: sistem varsayılanı).
#[derive(Debug, Clone, PartialEq, Default, Serialize, Deserialize)]
#[serde(default)]
pub struct DeviceEqs {
    pub devices: BTreeMap<String, EqSettings>,
    /// Çalan eğrinin sahibi olan aygıt.
    pub owner: Option<String>,
    /// En eski kayıttan yeniye aygıt sırası (sınırı aşınca baştan atılır).
    order: Vec<String>,
    /// Çıkış aygıtına göre kulaklık düzeltme profili (çevrimdışı çalışma için bantlar birlikte
    /// saklanır). Eski sürümler bu alanı yoksayar.
    #[serde(default, skip_serializing_if = "DeviceHeadphoneEqs::is_empty")]
    pub headphones: DeviceHeadphoneEqs,
}

impl DeviceEqs {
    pub fn sanitized(mut self) -> DeviceEqs {
        self.owner = self.owner.take().map(|o| clip_device_key(&o));
        // The owner always survives the cap (the rest keeps alphabetical order).
        let mut kept: BTreeMap<String, EqSettings> = BTreeMap::new();
        if let Some(o) = &self.owner
            && let Some(v) = self.devices.iter().find(|(k, _)| clip_device_key(k) == *o)
        {
            kept.insert(o.clone(), v.1.clone().sanitized());
        }
        for (k, v) in &self.devices {
            if kept.len() >= MAX_DEVICE_EQS {
                break;
            }
            kept.entry(clip_device_key(k))
                .or_insert_with(|| v.clone().sanitized());
        }
        self.devices = kept;
        self.order.retain(|k| self.devices.contains_key(k));
        for k in self.devices.keys() {
            if !self.order.contains(k) {
                self.order.push(k.clone());
            }
        }
        self.headphones = self.headphones.sanitized();
        self
    }

    /// Çalan eğri `current` aygıtın (şimdiki sahibin) eğrisi olarak saklanır.
    pub fn remember(&mut self, current: &EqSettings) {
        let Some(owner) = self.owner.clone() else {
            return;
        };
        self.devices.insert(owner.clone(), current.clone());
        self.touch(&owner);
        while self.devices.len() > MAX_DEVICE_EQS && !self.order.is_empty() {
            let oldest = self.order.remove(0);
            self.devices.remove(&oldest);
        }
    }

    /// Marks `key` the most recently used device (least recently used ones are dropped first).
    fn touch(&mut self, key: &str) {
        self.order.retain(|k| k != key);
        self.order.push(key.to_string());
    }

    /// A saved preset was deleted: stored curves pointing at it become the user's own ("Özel").
    pub fn forget_preset(&mut self, settings_id: &str) {
        for eq in self.devices.values_mut() {
            if eq.preset == settings_id {
                eq.preset = crate::eq::CUSTOM_PRESET_ID.to_string();
            }
        }
    }

    /// Aygıt `key` oldu: eski sahibin eğrisi saklanır, `key`'in saklı eğrisi (yoksa düz ve
    /// kapalı) döner. Sahip zaten `key` ise `None` (değişiklik yok).
    pub fn switch(&mut self, current: &EqSettings, key: &str) -> Option<EqSettings> {
        if self.owner.as_deref() == Some(key) {
            return None;
        }
        self.remember(current);
        self.owner = Some(key.to_string());
        self.touch(key);
        Some(self.devices.get(key).cloned().unwrap_or_default())
    }

    /// Özelliği açarken: şimdiki eğri `key` aygıtına aittir.
    pub fn adopt(&mut self, current: &EqSettings, key: &str) {
        self.owner = Some(key.to_string());
        if !self.devices.contains_key(key) {
            self.remember(current);
        }
    }
}

/// Denetim ve görünmez çift yönlü karakterleri temizler, uzunluğu `max` ile sınırlar.
fn clean_profile_text(s: &str, max: usize) -> String {
    let cleaned: String = s
        .chars()
        .filter(|&c| {
            !c.is_control()
                && !matches!(
                    c,
                    '\u{00AD}'
                        | '\u{061C}'
                        | '\u{180E}'
                        | '\u{200B}'
                        | '\u{200E}'
                        | '\u{200F}'
                        | '\u{202A}'..='\u{202E}'
                        | '\u{2060}'..='\u{2064}'
                        | '\u{2066}'..='\u{206F}'
                        | '\u{FEFF}'
                        | '\u{FFF9}'..='\u{FFFB}'
                )
        })
        .take(max.saturating_mul(2))
        .collect();
    cleaned
        .trim()
        .chars()
        .take(max)
        .collect::<String>()
        .trim()
        .to_string()
}

/// Yalnız geçerli `https://` bağlantılarını kabul eder (gösterim içindir, indirilmez).
fn clean_https_link(link: Option<String>) -> Option<String> {
    let raw = link?;
    let trimmed = raw.trim();
    if trimmed.is_empty() || trimmed.len() > 512 || trimmed.chars().any(char::is_control) {
        return None;
    }
    let parsed = reqwest::Url::parse(trimmed).ok()?;
    if parsed.scheme() != "https"
        || parsed.host_str().is_none()
        || !parsed.username().is_empty()
        || parsed.password().is_some()
    {
        return None;
    }
    Some(trimmed.to_string())
}

fn clip_device_key(key: &str) -> String {
    key.chars().take(256).collect()
}

fn headphone_device_key(key: &str) -> String {
    if key.is_empty() {
        DEFAULT_DEVICE_KEY.to_string()
    } else {
        clip_device_key(key)
    }
}

/// Çıkış aygıtıyla birlikte saklanan kulaklık düzeltme profili (çevrimdışı çalışma için
/// ön yükseltme ve tüm parametrik bantlar seçimin içinde tutulur).
#[derive(Debug, Clone, PartialEq, Default, Serialize, Deserialize)]
#[serde(default)]
pub struct HeadphoneProfile {
    pub id: String,
    pub vendor: String,
    pub product: String,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub details: String,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub author: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub link: Option<String>,
    pub params: ParametricParams,
}

impl HeadphoneProfile {
    /// Geçersiz bant/sayı içeren ya da adsız profiller `None` döner (kullanılmaz).
    pub fn sanitized(self) -> Option<HeadphoneProfile> {
        let params = self.params.validated()?;
        let id = clean_profile_text(&self.id, 160);
        let vendor = clean_profile_text(&self.vendor, 120);
        let product = clean_profile_text(&self.product, 160);
        if product.is_empty() && id.is_empty() {
            return None;
        }
        Some(HeadphoneProfile {
            id,
            vendor,
            product,
            details: clean_profile_text(&self.details, 200),
            author: clean_profile_text(&self.author, 80),
            link: clean_https_link(self.link),
            params,
        })
    }
}

/// Bir çıkış aygıtının kulaklık profili ayarı: kapatıp açmak seçili profili silmez.
#[derive(Debug, Clone, PartialEq, Default, Serialize, Deserialize)]
#[serde(default)]
pub struct HeadphoneEqSettings {
    pub enabled: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub profile: Option<HeadphoneProfile>,
}

impl HeadphoneEqSettings {
    /// Ses motoruna gönderilecek etkin parametreler; kapalıysa ya da profil yoksa `None`.
    pub fn active_params(&self) -> Option<&ParametricParams> {
        if self.enabled {
            self.profile.as_ref().map(|p| &p.params)
        } else {
            None
        }
    }

    /// Geçersiz profili düşürür; geçerli profil kapalıyken de korunur.
    pub fn sanitized(self) -> HeadphoneEqSettings {
        let profile = self.profile.and_then(HeadphoneProfile::sanitized);
        let enabled = self.enabled && profile.is_some();
        HeadphoneEqSettings { enabled, profile }
    }
}

/// Aygıta göre kulaklık profilleri (en çok [`MAX_DEVICE_EQS`] aygıt, en az kullanılan atılır).
#[derive(Debug, Clone, PartialEq, Default, Serialize, Deserialize)]
#[serde(default)]
pub struct DeviceHeadphoneEqs {
    pub devices: BTreeMap<String, HeadphoneEqSettings>,
    order: Vec<String>,
}

impl DeviceHeadphoneEqs {
    pub fn is_empty(&self) -> bool {
        self.devices.is_empty()
    }

    pub fn sanitized(self) -> DeviceHeadphoneEqs {
        let mut clean: BTreeMap<String, HeadphoneEqSettings> = BTreeMap::new();
        for (k, v) in self.devices {
            let v = v.sanitized();
            if v.profile.is_some() {
                clean.entry(headphone_device_key(&k)).or_insert(v);
            }
        }
        // Sırayı temizle ve yinelemeleri tekilleştir (son kullanım kazanır).
        let mut order: Vec<String> = Vec::new();
        for raw in self.order {
            let k = headphone_device_key(&raw);
            if clean.contains_key(&k) {
                order.retain(|x| x != &k);
                order.push(k);
            }
        }
        for k in clean.keys() {
            if !order.contains(k) {
                order.push(k.clone());
            }
        }
        while clean.len() > MAX_DEVICE_EQS && !order.is_empty() {
            let oldest = order.remove(0);
            clean.remove(&oldest);
        }
        DeviceHeadphoneEqs {
            devices: clean,
            order,
        }
    }

    pub fn get(&self, device_key: &str) -> Option<&HeadphoneEqSettings> {
        self.devices.get(&headphone_device_key(device_key))
    }

    /// `device_key` aygıtı için etkin parametrik eğri (kapalı ya da seçimsizse `None`).
    pub fn active_params(&self, device_key: &str) -> Option<&ParametricParams> {
        self.get(device_key)
            .and_then(HeadphoneEqSettings::active_params)
    }

    /// `device_key` aygıtına profil seçer ve etkinleştirir. Geçersiz profil reddedilir (`false`).
    pub fn select(&mut self, device_key: &str, profile: HeadphoneProfile) -> bool {
        let Some(profile) = profile.sanitized() else {
            return false;
        };
        let key = headphone_device_key(device_key);
        self.devices.insert(
            key.clone(),
            HeadphoneEqSettings {
                enabled: true,
                profile: Some(profile),
            },
        );
        self.touch(&key);
        while self.devices.len() > MAX_DEVICE_EQS && !self.order.is_empty() {
            let oldest = self.order.remove(0);
            self.devices.remove(&oldest);
        }
        true
    }

    /// Seçili profili kaybetmeden aygıt için kulaklık düzeltmesini açar/kapatır.
    pub fn set_enabled(&mut self, device_key: &str, enabled: bool) -> bool {
        let key = headphone_device_key(device_key);
        let Some(entry) = self.devices.get_mut(&key) else {
            return false;
        };
        if entry.profile.is_none() {
            return false;
        }
        entry.enabled = enabled;
        self.touch(&key);
        true
    }

    /// Aygıtın kayıtlı kulaklık profilini siler.
    pub fn clear(&mut self, device_key: &str) -> bool {
        let key = headphone_device_key(device_key);
        self.order.retain(|k| k != &key);
        self.devices.remove(&key).is_some()
    }

    fn touch(&mut self, key: &str) {
        self.order.retain(|k| k != key);
        self.order.push(key.to_string());
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::eq::EqSettings;

    fn curve(v: f32) -> EqParams {
        EqParams {
            preamp_db: -1.0,
            gains_db: [v; EQ_BANDS],
        }
    }

    #[test]
    fn user_presets_save_rename_delete_and_cap() {
        let mut p = UserPresets::default();
        let a = p.save("  Akşam  ", curve(2.0)).unwrap();
        assert_eq!(p.find(&a).unwrap().name, "Akşam");
        // Aynı ad (büyük/küçük harf farkıyla) güncellenir, yeni kayıt açılmaz.
        let again = p.save("akşam", curve(3.0)).unwrap();
        assert_eq!(a, again);
        assert_eq!(p.0.len(), 1);
        assert_eq!(p.find(&a).unwrap().gains_db[0], 3.0);
        // Hazır ayar adı ve boş ad reddedilir.
        assert_eq!(p.save("Rock", curve(1.0)), Err(PresetError::NameTaken));
        assert_eq!(p.save("   ", curve(1.0)), Err(PresetError::EmptyName));
        // Yeniden adlandırma.
        let b = p.save("Spor", curve(1.0)).unwrap();
        assert_eq!(p.rename(&b, "akşam"), Err(PresetError::NameTaken));
        assert_eq!(p.rename(&b, "Pop"), Err(PresetError::NameTaken));
        assert_eq!(p.rename("u99", "X"), Err(PresetError::NotFound));
        p.rename(&b, "Koşu").unwrap();
        assert_eq!(p.find(&b).unwrap().name, "Koşu");
        // Silme; kimlikler yeniden kullanılmaz.
        p.delete(&a).unwrap();
        assert_eq!(p.delete(&a), Err(PresetError::NotFound));
        let c = p.save("Yeni", curve(0.5)).unwrap();
        assert_ne!(c, a);
        // 30 sınırı.
        let mut full = UserPresets::default();
        for i in 0..MAX_USER_PRESETS {
            full.save(&format!("Ayar {i}"), curve(0.0)).unwrap();
        }
        assert_eq!(full.save("Bir fazla", curve(0.0)), Err(PresetError::Full));
        // Doluyken var olanı güncellemek yine olur.
        assert!(full.save("ayar 3", curve(2.0)).is_ok());
    }

    #[test]
    fn names_are_cleaned_and_values_clamped() {
        assert_eq!(clean_name("a\u{0}b\n c").as_deref(), Some("ab c"));
        let long = "x".repeat(200);
        assert_eq!(
            clean_name(&long).unwrap().chars().count(),
            MAX_PRESET_NAME_CHARS
        );
        let mut p = UserPresets::default();
        let id = p.save("Aşırı", curve(99.0)).unwrap();
        assert_eq!(p.find(&id).unwrap().gains_db[3], 12.0);
        let s = UserPresets(vec![
            UserEqPreset {
                id: "u1".into(),
                name: "Rock".into(),
                ..Default::default()
            },
            UserEqPreset {
                id: "x9".into(),
                name: "Kötü kimlik".into(),
                ..Default::default()
            },
            UserEqPreset {
                id: "u2".into(),
                name: "İyi".into(),
                gains_db: [50.0; EQ_BANDS],
                ..Default::default()
            },
            UserEqPreset {
                id: "u2".into(),
                name: "Yinelenen".into(),
                ..Default::default()
            },
        ])
        .sanitized();
        assert_eq!(s.0.len(), 1);
        assert_eq!(s.0[0].gains_db[0], 12.0);
        assert_eq!(s.0[0].settings_id(), "user:u2");
        assert!(s.find_by_settings_id("user:u2").is_some());
        assert_eq!(s.position_by_settings_id("user:u2"), Some(0));
        assert!(s.find_by_settings_id("rock").is_none());
    }

    #[test]
    fn each_device_keeps_its_own_curve_and_switches_automatically() {
        let flat = EqSettings::default();
        let bass = EqSettings::from_preset("bas").unwrap();
        let vocal = EqSettings::from_preset("vokal").unwrap();
        let mut book = DeviceEqs::default();
        // Özellik açılır: şimdiki (bas) eğri kulaklığındır.
        book.adopt(&bass, "kulaklik");
        assert_eq!(book.owner.as_deref(), Some("kulaklik"));
        // Aynı aygıt: değişiklik yok.
        assert_eq!(book.switch(&bass, "kulaklik"), None);
        // Hoparlöre geçince yeni aygıtın eğrisi yok: düz ve kapalı.
        let on_speaker = book.switch(&bass, "hoparlor").expect("switch");
        assert_eq!(on_speaker, flat);
        // Hoparlörde vokal seçilir; kulaklığa dönünce bas geri gelir, hoparlöre dönünce vokal.
        let back = book.switch(&vocal, "kulaklik").expect("switch back");
        assert_eq!(back, bass);
        let again = book.switch(&bass, "hoparlor").expect("switch again");
        assert_eq!(again, vocal);
        // Varsayılan aygıt anahtarı da bir aygıttır.
        let d = book.switch(&vocal, DEFAULT_DEVICE_KEY).expect("default");
        assert_eq!(d, flat);
        // The new owner is stored only once it is left (or its curve is edited).
        assert_eq!(book.devices.len(), 2);
    }

    #[test]
    fn device_book_is_bounded_and_survives_a_round_trip() {
        let mut book = DeviceEqs::default();
        let eq = EqSettings::from_preset("pop").unwrap();
        book.adopt(&eq, "d0");
        for i in 1..(MAX_DEVICE_EQS + 10) {
            book.switch(&eq, &format!("d{i}"));
        }
        book.remember(&eq);
        assert!(book.devices.len() <= MAX_DEVICE_EQS);
        // En eski aygıt atıldı, sonuncusu duruyor.
        assert!(!book.devices.contains_key("d0"));
        assert!(
            book.devices
                .contains_key(&format!("d{}", MAX_DEVICE_EQS + 9))
        );
        let json = serde_json::to_string(&book).unwrap();
        let back: DeviceEqs = serde_json::from_str(&json).unwrap();
        assert_eq!(back.sanitized(), book);
    }

    #[test]
    fn the_owner_survives_the_cap_and_least_recently_used_goes_first() {
        let eq = EqSettings::from_preset("pop").unwrap();
        let mut book = DeviceEqs::default();
        book.adopt(&eq, "ilk");
        for i in 0..(MAX_DEVICE_EQS - 1) {
            book.switch(&eq, &format!("d{i:03}"));
        }
        // "ilk" yeniden kullanılır: en eski olmaktan çıkar.
        book.switch(&eq, "ilk");
        book.switch(&eq, "yeni");
        book.remember(&eq);
        assert!(book.devices.contains_key("ilk"));
        assert!(book.devices.contains_key("yeni"));
        assert!(!book.devices.contains_key("d000"));
        // Kalıcı biçimden dönerken sahip korunur.
        let mut raw = book.clone();
        raw.owner = Some("zzz".into());
        for i in 0..60 {
            raw.devices.insert(format!("a{i:03}"), eq.clone());
        }
        raw.devices.insert("zzz".into(), eq.clone());
        let s = raw.sanitized();
        assert!(s.devices.len() <= MAX_DEVICE_EQS);
        assert!(s.devices.contains_key("zzz"));
    }

    #[test]
    fn deleting_a_saved_preset_clears_stored_references() {
        let mut book = DeviceEqs::default();
        let mut eq = EqSettings::from_preset("bas").unwrap();
        eq.preset = "user:u3".into();
        book.adopt(&eq, "bt");
        book.devices.insert("bt".into(), eq);
        book.forget_preset("user:u3");
        assert_eq!(book.devices["bt"].preset, crate::eq::CUSTOM_PRESET_ID);
    }

    fn sample_profile(id: &str, product: &str) -> HeadphoneProfile {
        HeadphoneProfile {
            id: id.into(),
            vendor: "Sennheiser".into(),
            product: product.into(),
            details: "Harman Target".into(),
            author: "oratory1990".into(),
            link: Some("https://www.dropbox.com/example".into()),
            params: ParametricParams {
                preamp_db: -5.5,
                bands: vec![crate::parametric::ParametricBand {
                    kind: crate::parametric::FilterKind::LowShelf,
                    frequency_hz: 105.0,
                    gain_db: 5.5,
                    q: 0.71,
                }],
            },
        }
    }

    #[test]
    fn headphone_profiles_are_per_device_offline_and_toggle_without_losing_choice() {
        let mut book = DeviceEqs::default();
        let hd650 = sample_profile("senn:hd650", "HD 650");
        let hd600 = sample_profile("senn:hd600", "HD 600");

        assert!(book.headphones.select("usb-dac", hd650.clone()));
        assert!(book.headphones.select("bt-cans", hd600.clone()));
        assert_eq!(
            book.headphones.active_params("usb-dac"),
            Some(&hd650.params)
        );
        assert_eq!(
            book.headphones.active_params("bt-cans"),
            Some(&hd600.params)
        );
        assert_eq!(book.headphones.active_params("speakers"), None);

        // Kapatıp açmak saklanan profili ve bantlarını korur.
        assert!(book.headphones.set_enabled("usb-dac", false));
        assert_eq!(book.headphones.active_params("usb-dac"), None);
        assert_eq!(
            book.headphones
                .get("usb-dac")
                .and_then(|s| s.profile.as_ref()),
            Some(&hd650)
        );
        assert!(book.headphones.set_enabled("usb-dac", true));
        assert_eq!(
            book.headphones.active_params("usb-dac"),
            Some(&hd650.params)
        );

        // Geçersiz profil (NaN / aralık dışı) reddedilir, eski seçim bozulmaz.
        let mut broken = hd650.clone();
        broken.params.preamp_db = f32::NAN;
        assert!(!book.headphones.select("usb-dac", broken));
        assert_eq!(
            book.headphones.active_params("usb-dac"),
            Some(&hd650.params)
        );

        // http:// bağlantı temizlenir, profilin geri kalanı kalır.
        let mut http_link = hd650.clone();
        http_link.link = Some("http://insecure.example/x".into());
        assert!(book.headphones.select("default", http_link));
        assert_eq!(
            book.headphones
                .get(DEFAULT_DEVICE_KEY)
                .and_then(|s| s.profile.as_ref())
                .and_then(|p| p.link.as_deref()),
            None
        );

        assert!(book.headphones.clear("bt-cans"));
        assert_eq!(book.headphones.get("bt-cans"), None);
    }

    #[test]
    fn old_device_eqs_load_unchanged_and_older_versions_ignore_headphones_field() {
        // Eski sürümün yazdığı JSON (headphones alanı yok).
        let mut legacy_book = DeviceEqs::default();
        let rock = EqSettings::from_preset("rock").unwrap();
        legacy_book.adopt(&rock, "hoparlor");
        let legacy_json = serde_json::to_string(&legacy_book).unwrap();
        assert!(
            !legacy_json.contains("headphones"),
            "boşken eski biçimle bire bir aynı olmalı"
        );
        let loaded: DeviceEqs = serde_json::from_str(&legacy_json).unwrap();
        assert!(loaded.headphones.is_empty());
        assert_eq!(loaded.sanitized(), legacy_book);

        // Yeni sürümün yazdığı JSON'ı eski sürümün şeması (headphones alanı yok) okuyabilir.
        #[derive(Debug, PartialEq, Default, Deserialize)]
        #[serde(default)]
        struct OldDeviceEqs {
            devices: BTreeMap<String, EqSettings>,
            owner: Option<String>,
            order: Vec<String>,
        }

        let mut modern = legacy_book.clone();
        modern
            .headphones
            .select("kulaklik", sample_profile("senn:hd650", "HD 650"));
        let modern_json = serde_json::to_string(&modern).unwrap();
        assert!(modern_json.contains("headphones"));

        let old_view: OldDeviceEqs = serde_json::from_str(&modern_json).unwrap();
        assert_eq!(old_view.devices, legacy_book.devices);
        assert_eq!(old_view.owner, legacy_book.owner);
        assert_eq!(old_view.order, legacy_book.order);

        let round_trip: DeviceEqs = serde_json::from_str(&modern_json).unwrap();
        assert_eq!(round_trip.sanitized(), modern);
    }

    #[test]
    fn headphone_device_keys_preserve_whitespace() {
        let mut book = DeviceHeadphoneEqs::default();
        assert!(book.select(" dac", sample_profile("a", "A")));
        assert!(book.select("dac", sample_profile("b", "B")));
        let book = book.sanitized();
        assert_eq!(book.get(" dac").unwrap().profile.as_ref().unwrap().id, "a");
        assert_eq!(book.get("dac").unwrap().profile.as_ref().unwrap().id, "b");
    }

    #[test]
    fn headphone_device_book_enforces_lru_cap() {
        let mut h = DeviceHeadphoneEqs::default();
        let p = sample_profile("p1", "Model");
        for i in 0..(MAX_DEVICE_EQS + 5) {
            assert!(h.select(&format!("dev-{i}"), p.clone()));
        }
        assert_eq!(h.devices.len(), MAX_DEVICE_EQS);
        assert!(!h.devices.contains_key("dev-0"));
        assert!(
            h.devices
                .contains_key(&format!("dev-{}", MAX_DEVICE_EQS + 4))
        );
    }
}
