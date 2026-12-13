//! Birlikte dinle canlı katmanı (WebSocket, Durable Object) ve sunucusuz anlık görüntü jetonu.
//!
//! Saf mantık (jeton, konum, geri çekilme, sapma, çerçeve ayrıştırma) bu dosyada test edilir; ağ
//! iş parçacığı yalnızca çerçeve taşır. Tel protokolü `services/sayac/worker.js` içindeki blok
//! başlığında belgelidir ve taşıma bağımsızdır (kendi röleye geçişte yalnız `canli_adres` değişir).
//!
//! Bu modül henüz `listen_together` ilişkisine bağlanmadı: eski HTTP yoklama yolu hâlâ çalışır.
#![allow(dead_code)] // Bağlama adımı (relay'in HTTP yoklamasının yerine geçmesi) sonraki adımda.

use std::net::TcpStream;
use std::time::Duration;

use crossbeam_channel::{Receiver, RecvTimeoutError, Sender, TryRecvError};
use flowy_integrations::deep_link::RELAY_ORIGIN;
use serde::{Deserialize, Serialize};
use tungstenite::{
    Message, WebSocket, client::IntoClientRequest, http::HeaderValue, http::header::AUTHORIZATION,
    stream::MaybeTlsStream,
};

use super::{DRIFT_MS, MAX_POSITION, display_name, valid_session};

/// Discord gizli sırrının (join secret) en çok karakter sayısı.
pub(super) const JETON_AZAMI: usize = 128;
const JETON_SURUMU: &str = "s1";
/// Ev sahibinin "ping" aralığı; sunucu bunu otomatik "pong" ile yanıtlar (faturalanmaz, uyandırmaz).
const PING_ARALIK: Duration = Duration::from_secs(30);
/// Çerçeve gelmeden geçebilecek en uzun süre; ardından yeniden bağlanılır.
const SESSIZLIK_AZAMI: Duration = Duration::from_secs(90);
/// Okuma zaman aşımı: bloke okumadan çıkıp durdurma ve ping kontrolü yapabilmek için kısa.
const OKUMA_ZAMAN_ASIMI: Duration = Duration::from_secs(5);
const GERI_CEKILME_TAVAN_SN: u64 = 60;

/// Canlı uç noktanın tabanı tek yerde: `RELAY_ORIGIN` (https) → `wss`. Kendi sunucumuza geçişte yalnız
/// bu fonksiyon ve `RELAY_ORIGIN` değişir.
pub(super) fn canli_adres(oturum: &str) -> String {
    format!(
        "{}/v1/oturum/{oturum}/canli",
        RELAY_ORIGIN.replacen("https://", "wss://", 1)
    )
}

/// Sunucusuz anlık görüntü: Discord gizli sırrında taşınır. Biçim (ASCII, ayrıştırıcı katı):
/// `s1.<oturum 32 hex>.<konuk 32 hex>.<video 11>.<konum ms>.<zaman unix ms>.<0|1>.<ad>`.
/// Ad son alandır, sığmazsa kısaltılır; diğer alanlara dokunulmaz.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) struct Jeton {
    pub oturum: String,
    pub konuk: String,
    pub video: String,
    pub konum: u64,
    pub zaman: u64,
    pub caliyor: bool,
    pub ad: String,
}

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
    let baslik = format!(
        "{JETON_SURUMU}.{}.{}.{}.{}.{}.{}.",
        jeton.oturum,
        jeton.konuk,
        jeton.video,
        jeton.konum,
        jeton.zaman,
        u8::from(jeton.caliyor),
    );
    let mut ad = display_name(&jeton.ad);
    while baslik.len() + ad.len() > JETON_AZAMI {
        ad.pop();
    }
    let metin = format!("{baslik}{ad}");
    (metin.len() <= JETON_AZAMI).then_some(metin)
}

pub(super) fn jeton_oku(metin: &str) -> Option<Jeton> {
    if metin.len() > JETON_AZAMI {
        return None;
    }
    let parcalar: Vec<&str> = metin.splitn(8, '.').collect();
    let [surum, oturum, konuk, video, konum, zaman, caliyor, ad] = parcalar.as_slice() else {
        return None;
    };
    if *surum != JETON_SURUMU || !valid_session(oturum) || !valid_session(konuk) {
        return None;
    }
    if !flowy_core::is_video_id(video) {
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
    Some(Jeton {
        oturum: (*oturum).into(),
        konuk: (*konuk).into(),
        video: (*video).into(),
        konum,
        zaman,
        caliyor,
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
            Kip::Canli => "Canlı eşitleme",
            Kip::Yedek => "Discord ile eşitlendi — duraklatma ve atlama karşıya gitmez",
        }
    }
}

/// Sunucudan gelen çerçeveler (`tip` alanıyla ayrılır). Bilinmeyen tür ayrıştırma hatasıdır.
#[derive(Debug, Clone, PartialEq, Deserialize)]
#[serde(tag = "tip", rename_all = "snake_case")]
pub(super) enum Cerceve {
    HosGeldin { durum: Option<Durum>, simdi: u64 },
    Durum(Durum),
    Ev { kod: String },
    Hata { kod: String },
}

/// Canlı durum: sunucu `simdi` ile birlikte gönderir (istemci saatiyle karşılaştırmak için).
#[derive(Debug, Clone, PartialEq, Deserialize)]
pub(super) struct Durum {
    pub sarki: String,
    pub konum: u64,
    pub caliyor: bool,
    pub zaman: u64,
    #[serde(default)]
    pub simdi: u64,
}

pub(super) fn cerceve_oku(metin: &str) -> Option<Cerceve> {
    let cerceve: Cerceve = serde_json::from_str(metin).ok()?;
    match &cerceve {
        Cerceve::Durum(d) | Cerceve::HosGeldin { durum: Some(d), .. }
            if !flowy_core::is_video_id(&d.sarki) =>
        {
            None
        }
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
}

/// Kimlik doğrulamalı WebSocket açar; kimlik başlıkta gider (URL'de değil).
pub(super) fn baglan(adres: &str, anahtar: &str) -> Option<WebSocket<MaybeTlsStream<TcpStream>>> {
    let mut istek = adres.into_client_request().ok()?;
    let deger = HeaderValue::from_str(&format!("Bearer {anahtar}")).ok()?;
    istek.headers_mut().insert(AUTHORIZATION, deger);
    let (soket, _) = tungstenite::connect(istek).ok()?;
    // Bilinmeyen TLS türü (özellik birleşimiyle gelebilir) okuma zaman aşımı kuramaz: kapalı başarısızlık.
    let ayarlandi = match soket.get_ref() {
        MaybeTlsStream::Plain(akis) => akis.set_read_timeout(Some(OKUMA_ZAMAN_ASIMI)).is_ok(),
        MaybeTlsStream::Rustls(akis) => akis
            .get_ref()
            .set_read_timeout(Some(OKUMA_ZAMAN_ASIMI))
            .is_ok(),
        _ => false,
    };
    ayarlandi.then_some(soket)
}

fn durduruldu(dur: &Receiver<()>) -> bool {
    !matches!(dur.try_recv(), Err(TryRecvError::Empty))
}

/// Canlı istemci iş parçacığı: bağlan, oku, ev sahibiyse ping gönder; kopunca geri çekilmeyle yeniden dene.
/// `dur` kapanınca (ya da gönderici düşünce) sessizce biter.
pub(super) fn istemci(adres: String, anahtar: String, olaylar: Sender<Olay>, dur: Receiver<()>) {
    let mut baglanti = Baglanti::yeni();
    loop {
        if durduruldu(&dur) {
            return;
        }
        let Some(mut soket) = baglan(&adres, &anahtar) else {
            let bekleme = baglanti.koptu();
            if !matches!(dur.recv_timeout(bekleme), Err(RecvTimeoutError::Timeout)) {
                return;
            }
            continue;
        };
        baglanti.basarili();
        let _ = olaylar.send(Olay::Bagli);
        let mut son_cerceve = std::time::Instant::now();
        let mut son_ping = std::time::Instant::now();
        loop {
            if durduruldu(&dur) {
                let _ = soket.close(None);
                return;
            }
            if son_ping.elapsed() >= PING_ARALIK {
                if soket.send(Message::Text("ping".into())).is_err() {
                    break;
                }
                son_ping = std::time::Instant::now();
            }
            if son_cerceve.elapsed() >= SESSIZLIK_AZAMI {
                break;
            }
            match soket.read() {
                Ok(Message::Text(metin)) => {
                    son_cerceve = std::time::Instant::now();
                    if let Some(cerceve) = cerceve_oku(metin.as_str()) {
                        let _ = olaylar.send(Olay::Cerceve(cerceve));
                    }
                }
                Ok(Message::Close(_))
                | Err(tungstenite::Error::ConnectionClosed | tungstenite::Error::AlreadyClosed) => {
                    break;
                }
                Ok(_) => son_cerceve = std::time::Instant::now(),
                Err(tungstenite::Error::Io(e))
                    if matches!(
                        e.kind(),
                        std::io::ErrorKind::WouldBlock | std::io::ErrorKind::TimedOut
                    ) => {}
                Err(_) => break,
            }
        }
        let _ = olaylar.send(Olay::Koptu);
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
            ad: ad.into(),
        }
    }

    #[test]
    fn jeton_gidis_donus_ve_128_karakter_sinirı() {
        let metin = jeton_yaz(&jeton("Ayşe")).expect("yazılmalı");
        assert!(metin.len() <= JETON_AZAMI);
        assert_eq!(jeton_oku(&metin), Some(jeton("Ayşe")));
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
    fn ayristirici_katidir() {
        assert!(jeton_oku("s2.x").is_none());
        let iyi = jeton_yaz(&jeton("")).unwrap();
        assert!(jeton_oku(&iyi.replacen("s1.", "s9.", 1)).is_none());
        assert!(jeton_oku(&iyi.replacen(OTURUM, "zz", 1)).is_none());
        assert!(jeton_oku(&iyi.replacen(VIDEO, "kisa", 1)).is_none());
        assert!(jeton_oku(&iyi.replacen(".1.", ".2.", 1)).is_none());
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
        let adres = canli_adres(OTURUM);
        assert!(adres.starts_with("wss://"));
        assert!(adres.ends_with(&format!("/v1/oturum/{OTURUM}/canli")));
        assert!(!adres.contains("https"));
    }

    #[test]
    fn cerceve_ayristirma_protokole_uyar() {
        let h = cerceve_oku(r#"{"tip":"hos_geldin","rol":"misafir","durum":null,"simdi":5}"#);
        assert!(matches!(
            h,
            Some(Cerceve::HosGeldin {
                durum: None,
                simdi: 5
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
    fn ev_durum_cercevesi_dort_alan() {
        let metin = ev_durum_yaz(VIDEO, 42, false);
        let v: serde_json::Value = serde_json::from_str(&metin).unwrap();
        assert_eq!(v.as_object().unwrap().len(), 4);
        assert_eq!(v["tip"], "durum");
        assert_eq!(v["konum"], 42);
    }
}
