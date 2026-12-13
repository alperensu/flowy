//! Birlikte dinle canlı katmanı (WebSocket, Durable Object) ve sunucusuz anlık görüntü jetonu.
//!
//! Saf mantık (jeton, konum, geri çekilme, sapma, çerçeve ayrıştırma) bu dosyada test edilir; ağ
//! iş parçacığı yalnızca çerçeve taşır. Tel protokolü `services/sayac/worker.js` içindeki blok
//! başlığında belgelidir ve taşıma bağımsızdır (kendi röleye geçişte yalnız `canli_adres` değişir).

use std::net::{TcpStream, ToSocketAddrs};
use std::time::{Duration, Instant};

use crossbeam_channel::{Receiver, RecvTimeoutError, Sender, TryRecvError, TrySendError, bounded};
use flowy_integrations::deep_link::RELAY_ORIGIN;

use crate::i18n::t;
use reqwest::blocking::Client;
use serde::{Deserialize, Serialize};
use tungstenite::{
    Message, WebSocket, client::IntoClientRequest, http::HeaderValue, http::header::AUTHORIZATION,
    stream::MaybeTlsStream,
};

use super::{DRIFT_MS, MAX_POSITION, display_name, valid_session};

/// Discord gizli sırrının (join secret) en çok karakter sayısı.
pub(super) const JETON_AZAMI: usize = 128;
/// Ping aralığı; sunucu bunu otomatik "pong" ile yanıtlar (faturalanmaz, uyandırmaz).
const PING_ARALIK: Duration = Duration::from_secs(30);
/// Çerçeve gelmeden geçebilecek en uzun süre; ardından yeniden bağlanılır.
const SESSIZLIK_AZAMI: Duration = Duration::from_secs(90);
/// Okuma zaman aşımı: bloke okumadan çıkıp durdurma ve ping kontrolü yapabilmek için kısa.
const OKUMA_ZAMAN_ASIMI: Duration = Duration::from_millis(150);
const BAGLANTI_ZAMAN_ASIMI: Duration = Duration::from_secs(4);
const CERCEVE_AZAMI: usize = 1024;
const GERI_CEKILME_TAVAN_SN: u64 = 60;
/// Sunucunun misafir üst sınırı (MISAFIR_SINIRI); daha büyük sayı bozuk çerçevedir.
pub(super) const MISAFIR_AZAMI: u32 = 20;

fn canli_adres_kur(taban: &str, oturum: &str) -> Option<String> {
    let konak = taban.strip_prefix("https://")?;
    if konak.is_empty() {
        return None;
    }
    Some(format!("wss://{konak}/v1/oturum/{oturum}/canli"))
}

/// Canlı uç noktanın tabanı tek yerde: `RELAY_ORIGIN` (https) → `wss`. Kendi sunucumuza geçişte yalnız
/// bu fonksiyon ve `RELAY_ORIGIN` değişir.
pub(super) fn canli_adres(oturum: &str) -> Option<String> {
    canli_adres_kur(RELAY_ORIGIN, oturum)
}

/// Sunucusuz anlık görüntü: Discord gizli sırrında taşınır (en çok 128 karakter). Biçim (ASCII, katı):
/// `s2.<oturum b36>.<konuk b36>.<video 11>.<konum ms>.<zaman unix ms>.<0|1>.<kaynak>.<tohum b36>.<dizin>.<ad>`.
/// Oturum ve konuk kimlikleri 128 bitlik değerin base-36 karşılığıdır (en çok 25 karakter). Kaynak, tohum ve
/// dizin isteğe bağlıdır (boşsa alan boş kalır). Ad son alandır; sığmazsa önce atılır, sonra jeton reddedilir.
#[derive(Clone, PartialEq, Eq)]
pub(super) struct Jeton {
    pub oturum: String,
    pub konuk: String,
    pub video: String,
    pub konum: u64,
    pub zaman: u64,
    pub caliyor: bool,
    pub kaynak: Option<String>,
    pub tohum: Option<u64>,
    pub dizin: Option<u32>,
    pub ad: String,
}

impl std::fmt::Debug for Jeton {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Jeton")
            .field("oturum", &self.oturum)
            .field("konuk", &"[gizli]")
            .field("video", &self.video)
            .field("konum", &self.konum)
            .field("zaman", &self.zaman)
            .field("caliyor", &self.caliyor)
            .field("kaynak", &self.kaynak)
            .field("tohum", &self.tohum)
            .field("dizin", &self.dizin)
            .field("ad", &self.ad)
            .finish()
    }
}

const KAYNAK_AZAMI: usize = 40;
const BASAMAK: &[u8] = b"0123456789abcdefghijklmnopqrstuvwxyz";

fn b36_yaz(mut n: u128) -> String {
    if n == 0 {
        return "0".into();
    }
    let mut bayt = Vec::new();
    while n > 0 {
        bayt.push(BASAMAK[(n % 36) as usize]);
        n /= 36;
    }
    bayt.reverse();
    String::from_utf8(bayt).unwrap_or_default()
}

fn b36_oku(metin: &str) -> Option<u128> {
    if metin.is_empty() || !metin.bytes().all(|b| BASAMAK.contains(&b)) {
        return None;
    }
    u128::from_str_radix(metin, 36).ok()
}

fn kaynak_gecerli(kaynak: &str) -> bool {
    !kaynak.is_empty()
        && kaynak.len() <= KAYNAK_AZAMI
        && kaynak
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'_' || b == b'-')
}

/// Sığdırma sırası: önce ad, sonra kaynak+tohum+dizin birlikte atılır (kimlikler asla kısaltılmaz).
pub(super) fn jeton_yaz(jeton: &Jeton) -> Option<String> {
    if !valid_session(&jeton.oturum)
        || !valid_session(&jeton.konuk)
        || !flowy_core::is_video_id(&jeton.video)
    {
        return None;
    }
    if jeton.konum > MAX_POSITION || jeton.zaman == 0 {
        return None;
    }
    let oturum = b36_yaz(u128::from_str_radix(&jeton.oturum, 16).ok()?);
    let konuk = b36_yaz(u128::from_str_radix(&jeton.konuk, 16).ok()?);
    let kaynak = match &jeton.kaynak {
        Some(k) if !kaynak_gecerli(k) => return None,
        Some(k) => k.clone(),
        None => String::new(),
    };
    let tohum = jeton
        .tohum
        .map(|t| b36_yaz(u128::from(t)))
        .unwrap_or_default();
    let dizin = jeton.dizin.map(|d| d.to_string()).unwrap_or_default();
    let ad = display_name(&jeton.ad);
    let kur = |kaynak: &str, tohum: &str, dizin: &str, ad: &str| {
        let baslik = format!(
            "s2.{oturum}.{konuk}.{}.{}.{}.{}.{kaynak}.{tohum}.{dizin}.",
            jeton.video,
            jeton.konum,
            jeton.zaman,
            u8::from(jeton.caliyor),
        );
        let metin = format!("{baslik}{ad}");
        (metin.len() <= JETON_AZAMI).then_some(metin)
    };
    kur(&kaynak, &tohum, &dizin, &ad)
        .or_else(|| kur(&kaynak, &tohum, &dizin, ""))
        .or_else(|| kur("", "", "", &ad))
        .or_else(|| kur("", "", "", ""))
}

/// Discord düğmesindeki bağlantıya konacak jeton: yalnız `[0-9A-Za-z._-]` içerir. Ad yalnız
/// `[0-9A-Za-z_-]` karakterlerinden oluşuyorsa korunur, aksi hâlde atılır (sunucu ve `flowy://`
/// doğrulaması ASCII'dir; konuk adsız davette "Arkadaşınla birlikte dinliyorsun" görür).
pub(super) fn jeton_baglanti(jeton: &Jeton) -> Option<String> {
    let ad = display_name(&jeton.ad);
    let guvenli = ad
        .bytes()
        .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'_' | b'-'));
    let metin = jeton_yaz(&Jeton {
        ad: if guvenli { ad } else { String::new() },
        ..jeton.clone()
    })?;
    flowy_integrations::deep_link::join_token_valid(&metin).then_some(metin)
}

pub(super) fn jeton_oku(metin: &str) -> Option<Jeton> {
    if metin.len() > JETON_AZAMI {
        return None;
    }
    let parcalar: Vec<&str> = metin.splitn(11, '.').collect();
    let [
        surum,
        oturum,
        konuk,
        video,
        konum,
        zaman,
        caliyor,
        kaynak,
        tohum,
        dizin,
        ad,
    ] = parcalar.as_slice()
    else {
        return None;
    };
    if *surum != "s2" || !flowy_core::is_video_id(video) {
        return None;
    }
    let oturum = format!("{:032x}", b36_oku(oturum)?);
    let konuk = format!("{:032x}", b36_oku(konuk)?);
    if !valid_session(&oturum) || !valid_session(&konuk) {
        return None;
    }
    let konum: u64 = konum.parse().ok()?;
    let zaman: u64 = zaman.parse().ok()?;
    if konum > MAX_POSITION || zaman == 0 {
        return None;
    }
    let caliyor = match *caliyor {
        "0" => false,
        "1" => true,
        _ => return None,
    };
    let kaynak = if kaynak.is_empty() {
        None
    } else if kaynak_gecerli(kaynak) {
        Some((*kaynak).to_owned())
    } else {
        return None;
    };
    let tohum = if tohum.is_empty() {
        None
    } else {
        Some(u64::try_from(b36_oku(tohum)?).ok()?)
    };
    let dizin = if dizin.is_empty() {
        None
    } else {
        let d: u32 = dizin.parse().ok()?;
        (dizin.len() == d.to_string().len()).then_some(d)
    };
    Some(Jeton {
        oturum,
        konuk,
        video: (*video).into(),
        konum,
        zaman,
        caliyor,
        kaynak,
        tohum,
        dizin,
        ad: display_name(ad),
    })
}

/// Konum, jetonun yazıldığı andan `simdi` anına kadar (yalnız çalıyorsa) ilerler; üst sınır şarkı süresi.
pub(super) fn konum_at(konum: u64, zaman: u64, simdi: u64, caliyor: bool) -> u64 {
    let ilerleme = if caliyor {
        simdi.saturating_sub(zaman)
    } else {
        0
    };
    konum.saturating_add(ilerleme).min(MAX_POSITION)
}

/// Yerel konum hedeften `DRIFT_MS` (1,5 sn) değil ama daha fazla sapmışsa hedef döner; aksi halde None.
pub(super) fn sapma_duzelt(yerel: u64, hedef: u64) -> Option<u64> {
    (yerel.abs_diff(hedef) > DRIFT_MS).then_some(hedef)
}

/// Yeniden bağlanma bekleme süresi: 1, 2, 4, ... 60 sn (deneme 0'dan başlar).
pub(super) fn geri_cekilme(deneme: u32) -> Duration {
    let saniye = 1u64.checked_shl(deneme.min(16)).unwrap_or(u64::MAX);
    Duration::from_secs(saniye.min(GERI_CEKILME_TAVAN_SN))
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum Kip {
    Canli,
    /// Canlı katman erişilemez: yalnız anlık görüntü (Discord) ile eşitleme.
    Yedek,
}

/// Bağlantı durumu ve geri çekilme. Canlı katman yoksa sessizce Yedek kipine geçer.
#[derive(Debug, Clone, Copy)]
pub(super) struct Baglanti {
    deneme: u32,
    kip: Kip,
}

impl Baglanti {
    pub(super) fn yeni() -> Self {
        Self {
            deneme: 0,
            kip: Kip::Yedek,
        }
    }

    pub(super) fn basarili(&mut self) {
        self.deneme = 0;
        self.kip = Kip::Canli;
    }

    /// Kopma ya da kurulamama: Yedek kipine geçer ve bir sonraki denemeye kadar beklenecek süreyi döner.
    pub(super) fn koptu(&mut self) -> Duration {
        self.kip = Kip::Yedek;
        let bekleme = geri_cekilme(self.deneme);
        self.deneme = self.deneme.saturating_add(1);
        bekleme
    }

    pub(super) fn kip(&self) -> Kip {
        self.kip
    }

    pub(super) fn durum_metni(&self) -> &'static str {
        match self.kip {
            Kip::Canli => t("Canlı eşitleme"),
            Kip::Yedek => t("Discord ile eşitlendi — duraklatma ve atlama karşıya gitmez"),
        }
    }
}

/// Sunucudan gelen çerçeveler (`tip` alanıyla ayrılır). Bilinmeyen tür ayrıştırma hatasıdır.
#[derive(Debug, Clone, PartialEq, Deserialize)]
#[serde(tag = "tip", rename_all = "snake_case")]
pub(super) enum Cerceve {
    HosGeldin {
        #[serde(rename = "rol")]
        _rol: Rol,
        durum: Option<Durum>,
        simdi: u64,
        /// Yalnız ortak kuyruğu bilen sunucu gönderir; yokken (eski sunucu) misafir öneri göndermez.
        #[serde(default)]
        ortak: Option<bool>,
    },
    Durum(Durum),
    Ev {
        kod: String,
    },
    Hata {
        kod: String,
    },
    /// Oturumdaki açık misafir sayısı (katılma/ayrılmada herkese, bağlanınca ev sahibine).
    Misafir {
        adet: u32,
    },
    /// Ortak kuyruk açıldı/kapandı (misafirlere).
    Kip {
        ortak: bool,
    },
    /// Misafir önerisi (yalnız ev sahibine; ortak kuyruk açıkken).
    Ekle {
        sarki: String,
    },
}

#[derive(Debug, Clone, PartialEq, Deserialize)]
#[serde(rename_all = "snake_case")]
pub(super) enum Rol {
    Host,
    Misafir,
}

/// Canlı durum: sunucu `simdi` ile birlikte gönderir (istemci saatiyle karşılaştırmak için).
#[derive(Debug, Clone, PartialEq, Deserialize)]
pub(super) struct Durum {
    #[serde(default, rename = "kayit")]
    _kayit: Option<u64>,
    pub sarki: String,
    pub konum: u64,
    pub caliyor: bool,
    pub zaman: u64,
    #[serde(default)]
    pub simdi: u64,
}

pub(super) fn cerceve_oku(metin: &str) -> Option<Cerceve> {
    let cerceve: Cerceve = serde_json::from_str(metin).ok()?;
    let gecerli = |d: &Durum, simdi| {
        flowy_core::is_video_id(&d.sarki)
            && d.konum <= MAX_POSITION
            && d.zaman > 0
            && d.zaman <= simdi
    };
    match &cerceve {
        Cerceve::Durum(d) if !gecerli(d, d.simdi) => None,
        Cerceve::HosGeldin {
            durum: Some(d),
            simdi,
            ..
        } if !gecerli(d, *simdi) => None,
        Cerceve::Misafir { adet } if *adet > MISAFIR_AZAMI => None,
        Cerceve::Ekle { sarki } if !flowy_core::is_video_id(sarki) => None,
        _ => Some(cerceve),
    }
}

/// Ev sahibi durum çerçevesi (protokol: yalnız dört alan).
#[derive(Serialize)]
pub(super) struct EvDurum<'a> {
    tip: &'static str,
    sarki: &'a str,
    konum: u64,
    caliyor: bool,
}

/// Ev sahibinin ortak kuyruk kip çerçevesi (protokol: tam iki alan).
pub(super) fn ev_kip_yaz(ortak: bool) -> String {
    serde_json::json!({ "tip": "kip", "ortak": ortak }).to_string()
}

/// Misafirin öneri çerçevesi (protokol: tam iki alan); geçersiz kimlikte `None`.
pub(super) fn misafir_ekle_yaz(sarki: &str) -> Option<String> {
    flowy_core::is_video_id(sarki)
        .then(|| serde_json::json!({ "tip": "ekle", "sarki": sarki }).to_string())
}

pub(super) fn ev_durum_yaz(sarki: &str, konum: u64, caliyor: bool) -> String {
    serde_json::to_string(&EvDurum {
        tip: "durum",
        sarki,
        konum,
        caliyor,
    })
    .unwrap_or_default()
}

/// İstemciden sunucuya ve geri: iş parçacığının sunduğu olaylar.
#[derive(Debug, Clone, PartialEq)]
pub(super) enum Olay {
    Bagli,
    Cerceve(Cerceve),
    Koptu,
    /// Oturum kalıcı olarak bitti (süre doldu, bütçe bitti, oturum yok ya da yetki reddedildi):
    /// iş parçacığı yeniden bağlanmayı bırakır.
    Bitti,
    /// Oturum oluşturma reddedildi; aynı isteği bu süreden önce tekrarlama.
    Kurulamadi(Duration),
}

/// Sunucu kapanış kodu oturumun kalıcı olarak bittiğini mi söylüyor? (4003 süre, 4029 bütçe).
/// 1008 (hız/yetki), 4001 (yeni ev sahibi), 1000 (gün devri) ve diğerleri geçicidir.
pub(super) fn kapanis_kalici(kod: u16) -> bool {
    matches!(kod, 4003 | 4029)
}

/// Yükseltme yanıtının HTTP durumu kalıcı mı? 401/403 yetki, 404/410 oturum yok/bitti; 429 yalnız
/// bütçe bittiğinde (Retry-After >= 600 sn) kalıcıdır, kısa bekleme isteyen 429 geçicidir.
pub(super) fn http_kalici(durum: u16, retry_after_sn: Option<u64>) -> bool {
    match durum {
        401 | 403 | 404 | 410 => true,
        429 => retry_after_sn.is_some_and(|sn| sn >= 600),
        _ => false,
    }
}

/// Bağlanma hatası: kalıcı olanda iş parçacığı yeniden denemez.
#[derive(Debug, PartialEq, Eq)]
enum BaglanHata {
    Gecici,
    Bekle(Duration),
    Kalici,
}

fn retry_after_saniye(metin: Option<&str>) -> Option<u64> {
    metin?.trim().parse().ok()
}

fn retry_after_bekle(
    retry_after: Option<u64>,
    varsayilan: u64,
    en_az: u64,
    en_cok: u64,
) -> Duration {
    Duration::from_secs(retry_after.unwrap_or(varsayilan).clamp(en_az, en_cok))
}

fn baglan_hatasi(durum: u16, retry_after: Option<u64>) -> BaglanHata {
    if http_kalici(durum, retry_after) {
        BaglanHata::Kalici
    } else if matches!(durum, 429 | 503) {
        BaglanHata::Bekle(retry_after_bekle(retry_after, 60, 5, 3600))
    } else {
        BaglanHata::Gecici
    }
}

type Soket = WebSocket<MaybeTlsStream<TcpStream>>;

/// Kimlik doğrulamalı WebSocket açar; kimlik başlıkta gider (URL'de değil). Yalnız `wss://` (TLS).
#[cfg(test)]
fn baglan(adres: &str, anahtar: &str) -> Option<Soket> {
    baglan_durumlu(adres, anahtar).ok()
}

fn baglan_durumlu(adres: &str, anahtar: &str) -> Result<Soket, BaglanHata> {
    use BaglanHata::Gecici;
    let mut istek = adres.into_client_request().map_err(|_| Gecici)?;
    if istek.uri().scheme_str() != Some("wss") {
        return Err(Gecici);
    }
    let deger = HeaderValue::from_str(&format!("Bearer {anahtar}")).map_err(|_| Gecici)?;
    istek.headers_mut().insert(AUTHORIZATION, deger);
    let uri = istek.uri();
    let port = uri.port_u16().unwrap_or(443);
    let adresler = (uri.host().ok_or(Gecici)?, port)
        .to_socket_addrs()
        .map_err(|_| Gecici)?;
    let bitis = Instant::now() + BAGLANTI_ZAMAN_ASIMI;
    let akis = adresler
        .into_iter()
        .find_map(|adres| {
            let kalan = bitis.checked_duration_since(Instant::now())?;
            TcpStream::connect_timeout(&adres, kalan).ok()
        })
        .ok_or(Gecici)?;
    akis.set_read_timeout(Some(BAGLANTI_ZAMAN_ASIMI))
        .map_err(|_| Gecici)?;
    akis.set_write_timeout(Some(BAGLANTI_ZAMAN_ASIMI))
        .map_err(|_| Gecici)?;
    let config = tungstenite::protocol::WebSocketConfig::default()
        .max_message_size(Some(CERCEVE_AZAMI))
        .max_frame_size(Some(CERCEVE_AZAMI));
    let (soket, _) = match tungstenite::client_tls_with_config(istek, akis, Some(config), None) {
        Ok(sonuc) => sonuc,
        Err(tungstenite::HandshakeError::Failure(tungstenite::Error::Http(yanit))) => {
            let retry_after = retry_after_saniye(
                yanit
                    .headers()
                    .get("retry-after")
                    .and_then(|v| v.to_str().ok()),
            );
            return Err(baglan_hatasi(yanit.status().as_u16(), retry_after));
        }
        Err(_) => return Err(Gecici),
    };
    let MaybeTlsStream::Rustls(akis) = soket.get_ref() else {
        return Err(Gecici);
    };
    akis.get_ref()
        .set_read_timeout(Some(OKUMA_ZAMAN_ASIMI))
        .map_err(|_| Gecici)?;
    Ok(soket)
}

/// Çalma ve bağlantı olayları sırayla teslim edilir. Öneriler kontrol olaylarının yerini dolduramaz.
fn olay_bildir(olaylar: &Sender<Olay>, dur: &Receiver<()>, olay: Olay) -> bool {
    let oneri = matches!(olay, Olay::Cerceve(Cerceve::Ekle { .. }));
    if oneri && olaylar.len() >= 96 {
        return true;
    }
    match olaylar.try_send(olay) {
        Ok(()) => true,
        Err(TrySendError::Disconnected(_)) => false,
        Err(TrySendError::Full(_)) if oneri => true,
        Err(TrySendError::Full(olay)) => crossbeam_channel::select! {
            send(olaylar, olay) -> sonuc => sonuc.is_ok(),
            recv(dur) -> _ => false,
        },
    }
}

fn durduruldu(dur: &Receiver<()>) -> bool {
    !matches!(dur.try_recv(), Err(TryRecvError::Empty))
}

pub(super) struct Kanal {
    _dur: Sender<()>,
    pub olaylar: Receiver<Olay>,
    pub yayin: Sender<String>,
}

impl Kanal {
    pub(super) fn baslat(oturum: String, anahtar: String, konuk: Option<String>) -> Option<Self> {
        let (dur, durdu) = bounded(1);
        let (olay, olaylar) = bounded(128);
        let (yayin, yayinlar) = bounded(1);
        std::thread::Builder::new()
            .name("flowy-birlikte-dinle".into())
            .spawn(move || istemci(oturum, anahtar, konuk, olay, durdu, yayinlar))
            .ok()?;
        Some(Self {
            _dur: dur,
            olaylar,
            yayin,
        })
    }
}

fn kurulum_bekle(durum: u16, retry_after: Option<u64>) -> Option<Duration> {
    if http_kalici(durum, retry_after) || (durum == 503 && retry_after.is_some_and(|sn| sn >= 600))
    {
        Some(retry_after_bekle(retry_after, 3600, 600, 86_400))
    } else {
        None
    }
}

fn oturum_ac(client: &Client, oturum: &str, anahtar: &str, konuk: &str) -> Result<bool, Duration> {
    let Ok(yanit) = client
        .post(format!("{RELAY_ORIGIN}/v1/oturum/{oturum}"))
        .bearer_auth(anahtar)
        .json(&serde_json::json!({ "konuk": konuk }))
        .send()
    else {
        return Ok(false);
    };
    let retry_after = retry_after_saniye(
        yanit
            .headers()
            .get("retry-after")
            .and_then(|v| v.to_str().ok()),
    );
    if let Some(bekle) = kurulum_bekle(yanit.status().as_u16(), retry_after) {
        return Err(bekle);
    }
    Ok(yanit.status() == reqwest::StatusCode::NO_CONTENT)
}

/// Canlı istemci iş parçacığı. Kanal düştüğünde soketi kapatır.
fn istemci(
    oturum: String,
    anahtar: String,
    mut konuk: Option<String>,
    olaylar: Sender<Olay>,
    dur: Receiver<()>,
    yayin: Receiver<String>,
) {
    let Some(adres) = canli_adres(&oturum) else {
        return;
    };
    let client = konuk.as_ref().and_then(|_| {
        Client::builder()
            .https_only(true)
            .redirect(reqwest::redirect::Policy::none())
            .timeout(BAGLANTI_ZAMAN_ASIMI)
            .build()
            .ok()
    });
    let mut baglanti = Baglanti::yeni();
    loop {
        if durduruldu(&dur) {
            return;
        }
        if let Some(anahtar_konuk) = &konuk
            && let Some(client) = &client
        {
            match oturum_ac(client, &oturum, &anahtar, anahtar_konuk) {
                Ok(true) => konuk = None,
                Ok(false) => {}
                Err(bekle) => {
                    olay_bildir(&olaylar, &dur, Olay::Kurulamadi(bekle));
                    return;
                }
            }
        }
        let sonuc = if konuk.is_none() && !durduruldu(&dur) {
            baglan_durumlu(&adres, &anahtar)
        } else {
            Err(BaglanHata::Gecici)
        };
        let mut soket = match sonuc {
            Ok(soket) => soket,
            Err(hata) => {
                let bekleme = match hata {
                    BaglanHata::Kalici => {
                        olay_bildir(&olaylar, &dur, Olay::Bitti);
                        return;
                    }
                    BaglanHata::Bekle(sure) => {
                        let _ = baglanti.koptu();
                        sure
                    }
                    BaglanHata::Gecici => baglanti.koptu(),
                };
                if !matches!(dur.recv_timeout(bekleme), Err(RecvTimeoutError::Timeout)) {
                    return;
                }
                continue;
            }
        };
        let mut kalici = false;
        let mut hazir = false;
        let mut son_cerceve = Instant::now();
        let mut son_ping = son_cerceve;
        loop {
            if durduruldu(&dur) {
                let _ = soket.close(None);
                return;
            }
            if hazir
                && let Ok(metin) = yayin.try_recv()
                && soket.send(Message::Text(metin.into())).is_err()
            {
                break;
            }
            if hazir && son_ping.elapsed() >= PING_ARALIK {
                if soket.send(Message::Text("ping".into())).is_err() {
                    break;
                }
                son_ping = Instant::now();
            }
            if son_cerceve.elapsed() >= SESSIZLIK_AZAMI
                || (!hazir && son_ping.elapsed() >= BAGLANTI_ZAMAN_ASIMI)
            {
                break;
            }
            match soket.read() {
                Ok(Message::Text(metin)) => {
                    son_cerceve = Instant::now();
                    if let Some(cerceve) = cerceve_oku(metin.as_str()) {
                        if !hazir {
                            if !matches!(cerceve, Cerceve::HosGeldin { .. }) {
                                continue;
                            }
                            hazir = true;
                            baglanti.basarili();
                            yayin.try_iter().for_each(drop);
                            if !olay_bildir(&olaylar, &dur, Olay::Bagli) {
                                break;
                            }
                        }
                        if !olay_bildir(&olaylar, &dur, Olay::Cerceve(cerceve)) {
                            break;
                        }
                    }
                }
                Ok(Message::Close(cerceve)) => {
                    kalici = cerceve.is_some_and(|c| kapanis_kalici(u16::from(c.code)));
                    break;
                }
                Err(tungstenite::Error::ConnectionClosed | tungstenite::Error::AlreadyClosed) => {
                    break;
                }
                Ok(_) => son_cerceve = Instant::now(),
                Err(tungstenite::Error::Io(e))
                    if matches!(
                        e.kind(),
                        std::io::ErrorKind::WouldBlock | std::io::ErrorKind::TimedOut
                    ) => {}
                Err(_) => break,
            }
        }
        if kalici {
            olay_bildir(&olaylar, &dur, Olay::Bitti);
            return;
        }
        if hazir && !olay_bildir(&olaylar, &dur, Olay::Koptu) {
            return;
        }
        let bekleme = baglanti.koptu();
        if !matches!(dur.recv_timeout(bekleme), Err(RecvTimeoutError::Timeout)) {
            return;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const OTURUM: &str = "0123456789abcdef0123456789abcdef";
    const KONUK: &str = "fedcba9876543210fedcba9876543210";
    const VIDEO: &str = "dQw4w9WgXcQ";

    fn jeton(ad: &str) -> Jeton {
        Jeton {
            oturum: OTURUM.into(),
            konuk: KONUK.into(),
            video: VIDEO.into(),
            konum: 83_000_000,
            zaman: 1_800_000_000_000,
            caliyor: true,
            kaynak: None,
            tohum: None,
            dizin: None,
            ad: ad.into(),
        }
    }

    #[test]
    fn jeton_gidis_donus_kimlikleri_base36_ile_kisaltir() {
        let metin = jeton_yaz(&jeton("Ayşe")).expect("yazılmalı");
        assert!(metin.len() <= JETON_AZAMI);
        assert!(metin.starts_with("s2."));
        assert_eq!(jeton_oku(&metin), Some(jeton("Ayşe")));
    }

    #[test]
    fn baglanti_jetonu_ascii_guvenlidir_ve_okunur() {
        let mut j = jeton("Ali-1_x");
        j.kaynak = Some("PLabc_DEF-123".into());
        j.tohum = Some(7);
        j.dizin = Some(3);
        let metin = jeton_baglanti(&j).expect("yazılmalı");
        assert!(flowy_integrations::deep_link::join_token_valid(&metin));
        assert_eq!(jeton_oku(&metin), Some(j));
        for ad in ["Ayşe", "Ali Veli", "a.b", "<b>"] {
            let metin = jeton_baglanti(&jeton(ad)).expect("yazılmalı");
            assert!(
                flowy_integrations::deep_link::join_token_valid(&metin),
                "{ad}"
            );
            assert_eq!(jeton_oku(&metin), Some(jeton("")), "{ad}");
        }
    }

    #[test]
    fn kaynak_tohum_ve_dizin_tasinir() {
        let mut j = jeton("Ali");
        j.kaynak = Some("PLabc_DEF-123".into());
        j.tohum = Some(u64::MAX);
        j.dizin = Some(42);
        let metin = jeton_yaz(&j).expect("yazılmalı");
        assert!(metin.len() <= JETON_AZAMI);
        assert_eq!(jeton_oku(&metin), Some(j));
    }

    #[test]
    fn en_uzun_kimliklerle_bile_sigar_ve_eniyi_alanlar_birakilir() {
        let mut j = jeton(&"Ç".repeat(100));
        j.oturum = "f".repeat(32);
        j.konuk = "f".repeat(32);
        j.kaynak = Some("k".repeat(KAYNAK_AZAMI));
        j.tohum = Some(u64::MAX);
        j.dizin = Some(9999);
        j.konum = MAX_POSITION;
        j.zaman = 1_800_000_000_000;
        let metin = jeton_yaz(&j).expect("kimlikler ve konum sığmalı");
        assert!(metin.len() <= JETON_AZAMI);
        let geri = jeton_oku(&metin).expect("okunmalı");
        assert_eq!(geri.oturum, j.oturum);
        assert_eq!(geri.konuk, j.konuk);
        assert_eq!(geri.konum, j.konum);
        assert!(geri.ad.is_empty(), "ad ilk atılan alandır");
        // Kaynak+tohum+dizin birlikte ya tam kalır ya tamamen atılır; asla kısaltılmaz.
        match (&geri.kaynak, &geri.tohum, &geri.dizin) {
            (Some(k), Some(t), Some(d)) => {
                assert_eq!(k, &j.kaynak.clone().unwrap());
                assert_eq!(*t, u64::MAX);
                assert_eq!(*d, 9999);
            }
            (None, None, None) => {}
            other => panic!("kaynak alanları yarım kaldı: {other:?}"),
        }
    }

    #[test]
    fn uzun_ad_kisaltilir_ama_diger_alanlar_korunur() {
        let uzun = "Çok Uzun İsim ".repeat(20);
        let metin = jeton_yaz(&jeton(&uzun)).expect("ad kısaltılmalı, jeton yazılmalı");
        assert!(metin.len() <= JETON_AZAMI);
        let geri = jeton_oku(&metin).expect("okunmalı");
        assert_eq!(geri.oturum, OTURUM);
        assert_eq!(geri.konum, 83_000_000);
        assert!(!geri.ad.is_empty());
        assert!(uzun.starts_with(&geri.ad));
    }

    #[test]
    fn gecersiz_kaynak_jetonu_reddeder() {
        let mut j = jeton("");
        j.kaynak = Some("boşluk var".into());
        assert!(jeton_yaz(&j).is_none());
        let mut j = jeton("");
        j.kaynak = Some("x".repeat(KAYNAK_AZAMI + 1));
        assert!(jeton_yaz(&j).is_none());
    }

    #[test]
    fn ayristirici_katidir() {
        assert!(jeton_oku("s1.x").is_none());
        let iyi = jeton_yaz(&jeton("")).unwrap();
        assert!(jeton_oku(&iyi.replacen("s2.", "s9.", 1)).is_none());
        assert!(jeton_oku(&iyi.replacen(".1.", ".2.", 1)).is_none());
        assert!(jeton_oku(&iyi.replacen(VIDEO, "kisa", 1)).is_none());
        assert!(jeton_oku(&iyi.replacen("s2.", "s2.ZZ-", 1)).is_none());
        assert!(jeton_oku(&format!("{iyi}{}", "x".repeat(200))).is_none());
    }

    #[test]
    fn gecersiz_jeton_yazilmaz() {
        let mut j = jeton("");
        j.konum = MAX_POSITION + 1;
        assert!(jeton_yaz(&j).is_none());
        let mut j = jeton("");
        j.zaman = 0;
        assert!(jeton_yaz(&j).is_none());
    }

    #[test]
    fn konum_yalniz_calarken_ilerler_ve_sinirda_durur() {
        assert_eq!(konum_at(1_000, 5_000, 9_000, true), 5_000);
        assert_eq!(konum_at(1_000, 5_000, 9_000, false), 1_000);
        assert_eq!(konum_at(1_000, 9_000, 5_000, true), 1_000);
        assert_eq!(konum_at(MAX_POSITION, 0, 1, true), MAX_POSITION);
    }

    #[test]
    fn sapma_esigi_1500_ms() {
        assert_eq!(DRIFT_MS, 1_500);
        assert_eq!(sapma_duzelt(10_000, 11_500), None);
        assert_eq!(sapma_duzelt(10_000, 11_501), Some(11_501));
        assert_eq!(sapma_duzelt(11_501, 10_000), Some(10_000));
    }

    #[test]
    fn geri_cekilme_ustel_ve_tavanli() {
        let sn: Vec<u64> = (0..8).map(|d| geri_cekilme(d).as_secs()).collect();
        assert_eq!(sn, vec![1, 2, 4, 8, 16, 32, 60, 60]);
        assert_eq!(geri_cekilme(u32::MAX).as_secs(), 60);
    }

    #[test]
    fn canli_yoksa_yedek_kipte_kalir_ve_metin_turkce() {
        let mut b = Baglanti::yeni();
        assert_eq!(b.kip(), Kip::Yedek);
        assert_eq!(b.koptu(), Duration::from_secs(1));
        assert_eq!(b.koptu(), Duration::from_secs(2));
        assert_eq!(b.kip(), Kip::Yedek);
        assert!(b.durum_metni().starts_with("Discord ile eşitlendi"));
        b.basarili();
        assert_eq!(b.kip(), Kip::Canli);
        assert_eq!(b.durum_metni(), "Canlı eşitleme");
        assert_eq!(
            b.koptu(),
            Duration::from_secs(1),
            "başarı geri çekilmeyi sıfırlar"
        );
    }

    #[test]
    fn canli_adres_wss_ve_tek_kaynak() {
        let adres = canli_adres(OTURUM).expect("https tabanından wss kurulmalı");
        assert!(adres.starts_with("wss://"));
        assert!(adres.ends_with(&format!("/v1/oturum/{OTURUM}/canli")));
        assert!(!adres.contains("https"));
        assert_eq!(
            canli_adres_kur("https://ornek.test", OTURUM).as_deref(),
            Some("wss://ornek.test/v1/oturum/0123456789abcdef0123456789abcdef/canli")
        );
        assert!(canli_adres_kur("http://ornek.test", OTURUM).is_none());
        assert!(canli_adres_kur("ws://ornek.test", OTURUM).is_none());
        assert!(canli_adres_kur("https://", OTURUM).is_none());
    }

    #[test]
    fn baglan_duz_ws_ve_https_semasini_reddeder() {
        assert!(baglan("ws://127.0.0.1:1/v1/oturum/test/canli", KONUK).is_none());
        assert!(baglan("http://127.0.0.1:1/v1/oturum/test/canli", KONUK).is_none());
        assert!(baglan("https://127.0.0.1:1/v1/oturum/test/canli", KONUK).is_none());
    }

    #[test]
    fn jeton_debug_konuk_anahtarini_gizler() {
        let cikti = format!("{:?}", jeton("Ayşe"));
        assert!(!cikti.contains(KONUK));
        assert!(cikti.contains("[gizli]"));
        assert!(cikti.contains(OTURUM));
    }

    #[test]
    fn cerceve_ayristirma_protokole_uyar() {
        let h = cerceve_oku(r#"{"tip":"hos_geldin","rol":"misafir","durum":null,"simdi":5}"#);
        assert!(matches!(
            h,
            Some(Cerceve::HosGeldin {
                durum: None,
                simdi: 5,
                ortak: None,
                ..
            })
        ));
        let d = cerceve_oku(&format!(
            r#"{{"tip":"durum","sarki":"{VIDEO}","konum":10,"caliyor":true,"zaman":7,"simdi":9}}"#
        ));
        assert!(matches!(
            d,
            Some(Cerceve::Durum(Durum {
                konum: 10,
                zaman: 7,
                ..
            }))
        ));
        assert!(matches!(
            cerceve_oku(r#"{"tip":"ev","kod":"ev_kapandi"}"#),
            Some(Cerceve::Ev { .. })
        ));
        assert!(cerceve_oku(r#"{"tip":"bilinmeyen"}"#).is_none());
        assert!(
            cerceve_oku(
                r#"{"tip":"durum","sarki":"kisa","konum":1,"caliyor":true,"zaman":1,"simdi":1}"#
            )
            .is_none()
        );
        assert!(cerceve_oku("{bozuk").is_none());
    }

    #[test]
    fn misafir_cercevesi_ve_kalici_kapanis() {
        assert_eq!(
            cerceve_oku(r#"{"tip":"misafir","adet":2}"#),
            Some(Cerceve::Misafir { adet: 2 })
        );
        assert!(cerceve_oku(r#"{"tip":"misafir","adet":21}"#).is_none());
        assert!(cerceve_oku(r#"{"tip":"misafir","adet":-1}"#).is_none());
        assert!(cerceve_oku(r#"{"tip":"misafir"}"#).is_none());
        // Kalıcı: süre doldu ve bütçe bitti. Geçici: hız, yeni ev sahibi, gün devri, ağ.
        assert!(kapanis_kalici(4003) && kapanis_kalici(4029));
        for kod in [1000, 1006, 1008, 1009, 1011, 4001] {
            assert!(!kapanis_kalici(kod), "{kod}");
        }
        for durum in [401, 403, 404, 410] {
            assert!(http_kalici(durum, None), "{durum}");
        }
        assert!(
            http_kalici(429, Some(3600)),
            "bütçe bitti: Retry-After 3600"
        );
        assert!(!http_kalici(429, Some(60)), "bağlantı hızı: kısa bekleme");
        assert!(!http_kalici(429, None));
        assert!(!http_kalici(503, Some(1)));
    }

    #[test]
    fn ortak_kuyruk_cerceveleri_tam_iki_alan() {
        let kip: serde_json::Value = serde_json::from_str(&ev_kip_yaz(true)).unwrap();
        assert_eq!(kip.as_object().unwrap().len(), 2);
        assert_eq!(kip["tip"], "kip");
        assert_eq!(kip["ortak"], true);
        let ekle: serde_json::Value =
            serde_json::from_str(&misafir_ekle_yaz(VIDEO).unwrap()).unwrap();
        assert_eq!(ekle.as_object().unwrap().len(), 2);
        assert_eq!(ekle["sarki"], VIDEO);
        assert!(misafir_ekle_yaz("kisa").is_none());
        assert!(misafir_ekle_yaz("\"},\"x\":1").is_none());
        assert_eq!(
            cerceve_oku(&format!(r#"{{"tip":"ekle","sarki":"{VIDEO}"}}"#)),
            Some(Cerceve::Ekle {
                sarki: VIDEO.into()
            })
        );
        assert!(cerceve_oku(r#"{"tip":"ekle","sarki":"kisa"}"#).is_none());
        assert_eq!(
            cerceve_oku(r#"{"tip":"ekle","sarki":"dQw4w9WgXcQ","fazla":true}"#),
            Some(Cerceve::Ekle {
                sarki: VIDEO.into()
            })
        );
        assert_eq!(
            cerceve_oku(r#"{"tip":"kip","ortak":true,"fazla":true}"#),
            Some(Cerceve::Kip { ortak: true })
        );
        assert_eq!(
            cerceve_oku(r#"{"tip":"kip","ortak":true}"#),
            Some(Cerceve::Kip { ortak: true })
        );
        assert!(matches!(
            cerceve_oku(
                r#"{"tip":"hos_geldin","rol":"misafir","durum":null,"simdi":5,"ortak":true}"#
            ),
            Some(Cerceve::HosGeldin {
                ortak: Some(true),
                ..
            })
        ));
    }

    #[test]
    fn suggestion_bursts_leave_room_for_control_events() {
        let (tx, rx) = bounded(128);
        let (_stop, stop_rx) = bounded(1);
        for _ in 0..200 {
            assert!(olay_bildir(
                &tx,
                &stop_rx,
                Olay::Cerceve(Cerceve::Ekle {
                    sarki: VIDEO.into()
                })
            ));
        }
        assert!(olay_bildir(
            &tx,
            &stop_rx,
            Olay::Cerceve(Cerceve::Misafir { adet: 20 })
        ));
        assert!(olay_bildir(&tx, &stop_rx, Olay::Bitti));
        let events = rx.try_iter().collect::<Vec<_>>();
        assert_eq!(events.len(), 98);
        assert_eq!(
            &events[96..],
            &[Olay::Cerceve(Cerceve::Misafir { adet: 20 }), Olay::Bitti]
        );
    }

    #[test]
    fn permanent_creation_rejections_respect_retry_after() {
        assert_eq!(
            kurulum_bekle(429, Some(3600)),
            Some(Duration::from_secs(3600))
        );
        assert_eq!(
            kurulum_bekle(503, Some(3600)),
            Some(Duration::from_secs(3600))
        );
        assert!(kurulum_bekle(403, None).is_some());
        assert_eq!(kurulum_bekle(429, Some(60)), None);
    }

    #[test]
    fn ev_durum_cercevesi_dort_alan() {
        let metin = ev_durum_yaz(VIDEO, 42, false);
        let v: serde_json::Value = serde_json::from_str(&metin).unwrap();
        assert_eq!(v.as_object().unwrap().len(), 4);
        assert_eq!(v["tip"], "durum");
        assert_eq!(v["konum"], 42);
    }

    #[test]
    fn incoming_frames_ignore_unknown_fields_for_forward_compatibility() {
        assert!(matches!(
            cerceve_oku(&format!(
                r#"{{"tip":"hos_geldin","rol":"misafir","durum":{{"sarki":"{VIDEO}","konum":5,"caliyor":true,"zaman":1,"simdi":2,"yeni_alan":true}},"simdi":5,"gelecek":"x"}}"#
            )),
            Some(Cerceve::HosGeldin {
                durum: Some(Durum { konum: 5, .. }),
                simdi: 5,
                ..
            })
        ));
        assert!(matches!(
            cerceve_oku(&format!(
                r#"{{"tip":"durum","sarki":"{VIDEO}","konum":10,"caliyor":false,"zaman":7,"simdi":9,"ek":123}}"#
            )),
            Some(Cerceve::Durum(Durum { konum: 10, .. }))
        ));
    }

    #[test]
    fn upgrade_429_and_503_honour_clamped_retry_after_header() {
        assert_eq!(retry_after_saniye(Some(" 45 ")), Some(45));
        assert_eq!(retry_after_saniye(Some("abc")), None);
        assert_eq!(retry_after_saniye(None), None);

        assert_eq!(
            baglan_hatasi(429, None),
            BaglanHata::Bekle(Duration::from_secs(60))
        );
        assert_eq!(
            baglan_hatasi(429, Some(1)),
            BaglanHata::Bekle(Duration::from_secs(5))
        );
        assert_eq!(
            baglan_hatasi(429, Some(60)),
            BaglanHata::Bekle(Duration::from_secs(60))
        );
        assert_eq!(
            baglan_hatasi(429, Some(599)),
            BaglanHata::Bekle(Duration::from_secs(599))
        );
        assert_eq!(baglan_hatasi(429, Some(600)), BaglanHata::Kalici);
        assert_eq!(baglan_hatasi(429, Some(3600)), BaglanHata::Kalici);

        assert_eq!(
            baglan_hatasi(503, None),
            BaglanHata::Bekle(Duration::from_secs(60))
        );
        assert_eq!(
            baglan_hatasi(503, Some(1)),
            BaglanHata::Bekle(Duration::from_secs(5))
        );
        assert_eq!(
            baglan_hatasi(503, Some(3600)),
            BaglanHata::Bekle(Duration::from_secs(3600))
        );
        assert_eq!(
            baglan_hatasi(503, Some(9999)),
            BaglanHata::Bekle(Duration::from_secs(3600))
        );

        assert_eq!(baglan_hatasi(500, Some(30)), BaglanHata::Gecici);
        assert_eq!(baglan_hatasi(403, None), BaglanHata::Kalici);
    }
}
