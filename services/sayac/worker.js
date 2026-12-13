// Flowy dinlenme sayacı: bağımlılıksız modül Worker'ı.
// Bağlamalar: DB (D1, flowy-sayac), SINIR / SINIR_YAZ / SINIR_GERI (Rate Limiting: okuma, yazma, geri bildirim).
// Hiçbir kimlik (IP, kullanıcı aracısı, hesap) saklanmaz ya da loglanmaz.

import {
  GUNLUK_GERI_BILDIRIM,
  GUNLUK_YAZIM_BUTCESI,
  MALIYET_SANATCI,
  MALIYET_SARKI,
  MALIYET_GERI,
  DISCORD_SAATLIK,
  GUNLUK_SINIR,
  GUNLUK_YENI_SARKI,
  GUNLUK_YENI_SANATCI,
  OKU,
  OTURUM_OMUR,
  OTURUM_MEZAR_SURESI,
  OTURUM_YAZIM_BUTCESI,
  OTURUM_YENI_IP_GUNLUK,
  OTURUM_GUNLUK_OTURUM,
  MALIYET_YENI,
  MISAFIR_SINIRI,
  MISAFIR_IP_SINIRI,
  CANLI_MESAJ_AZAMI,
  CANLI_HIZ,
  CANLI_BAGLANTI_IP_HIZ,
  KONUM_KAYIT_ARALIK,
  OTURUM_GUNLUK_ISTEK,
  OTURUM_MISAFIR_GUNLUK_ISTEK,
  ISTEK_KAYIT_ADIMI,
  seam,
  UPSERT,
  SARKI_UPSERT,
  HARCA,
} from './sabitler.js';

const KANAL = /^UC[A-Za-z0-9_-]{22}$/;
const SARKI = /^[A-Za-z0-9_-]{11}$/;
const sarkiKimligi = (id) => typeof id === 'string' && id.length === 11 && SARKI.test(id);
const GOVDE_SINIRI = 1024;
const TOPLU_SINIR = 50;
const GERI_GOVDE_SINIRI = 12 * 1024;
const SURUM = /^[0-9A-Za-z.+_-]{1,20}$/;
const METIN_SINIRI = 2000;
// Günlük toplam geri bildirim üst sınırı (kötüye kullanıma karşı). `env.GUNLUK_GERI_BILDIRIM` ile değişir.
// D1 ücretsiz planı günde 100 bin satır yazımına izin verir; bunun altında kalan küresel bütçe.
// Ücretlendirilen yazım maliyeti (satır + indeks + bütçe satırı) isteğe göre.
// Discord'a saatte en çok bu kadar geri bildirim iletilir (fazlası yalnız saklanır).
const DISCORD_METIN = 1000;
// Her kova kendi bağlamasını kullanır (sınırlar bağlama başına tanımlanır).
const KOVA_BAGLAMA = { oku: 'SINIR', yaz: 'SINIR_YAZ', geri: 'SINIR_GERI' };

const sayi = (deger, varsayilan) => (Number(deger) > 0 ? Math.floor(Number(deger)) : varsayilan);

// Sanatçı başına günlük artış sınırı (istemciden bağımsız sezgisel koruma). Sınır aşılınca
// istek yine 204 döner ama sayaç artmaz. `env.GUNLUK_SINIR` ile değiştirilebilir.

// Atomik UPSERT: aynı (sanatçı, ay) satırı hem aylık toplamı hem bugünkü adedi tutar.
// SQLite'ta SET sağ tarafı güncelleme öncesi değerleri okur.
// Yeni (sanatçı, ay) satırı kotası: mevcut satırlar kotayı kullanmaz, tetikleyici yeni satırı sayar.
// Günlük sınır dolunca DO UPDATE çalışmaz (satır yeniden yazılmaz).
// Mevcut şarkılar yeni satır kotasını kullanmaz. INSERT tetikleyicisi kotayı aynı işlemde tüketir.

// Küresel atomik bütçe: tek koşullu artış, değişen satır yoksa bütçe dolmuştur.


/** Ay her zaman sunucu saatinden türetilir (UTC, YYYY-MM); istemciden ay kabul edilmez. */
export function ayBul(simdi = new Date()) {
  return simdi.toISOString().slice(0, 7);
}

function yanit(durum, govde = null, ekBasliklar = {}) {
  const basliklar = new Headers(ekBasliklar);
  let icerik = null;
  if (govde !== null) {
    basliklar.set('Content-Type', 'application/json; charset=utf-8');
    icerik = JSON.stringify(govde);
  }
  return new Response(icerik, { status: durum, headers: basliklar });
}

export function gunBul(simdi = new Date()) {
  return simdi.toISOString().slice(0, 10);
}

/** Gövdeyi en çok `sinir` bayt okur; aşarsa null döner. */
async function govdeOku(request, sinir) {
  const bildirilen = Number(request.headers.get('Content-Length'));
  if (Number.isFinite(bildirilen) && bildirilen > sinir) return null;
  if (!request.body) return new Uint8Array(0);
  const okuyucu = request.body.getReader();
  const parcalar = [];
  let toplam = 0;
  for (;;) {
    const { done, value } = await okuyucu.read();
    if (done) break;
    toplam += value.byteLength;
    if (toplam > sinir) {
      await okuyucu.cancel();
      return null;
    }
    parcalar.push(value);
  }
  const bayt = new Uint8Array(toplam);
  let konum = 0;
  for (const p of parcalar) {
    bayt.set(p, konum);
    konum += p.byteLength;
  }
  return bayt;
}

/**
 * İlgili hız sınırı bağlaması yoksa ya da arızalıysa istek reddedilir (GET dahil);
 * yalnızca açıkça işaretlenmiş yerel geliştirmede bağlamasız çalışılır.
 */
async function sinirDurumu(env, request, kova) {
  const baglama = env[KOVA_BAGLAMA[kova]];
  if (!baglama) return env.YEREL_GELISTIRME === '1' ? 'tamam' : 'ariza';
  // IP yalnızca bu isteğin geçici anahtarıdır; hiçbir yere yazılmaz. Okuma, yazma ve geri
  // bildirim ayrı kovalardadır: sayfa gezmek dinleme bildirimini düşürmez.
  const anahtar = `${kova}:${request.headers.get('CF-Connecting-IP') || 'bilinmiyor'}`;
  try {
    const { success } = await baglama.limit({ key: anahtar });
    return success ? 'tamam' : 'asildi';
  } catch {
    return 'ariza';
  }
}

/** Küresel günlük yazım bütçesinden `maliyet` satır harcar; bütçe doluysa false. */
async function butceHarca(env, simdi, maliyet) {
  const gun = gunBul(simdi);
  const { meta } = await env.DB.prepare(HARCA)
    .bind(`yazim:${gun}`, maliyet, sayi(env.GUNLUK_YAZIM_BUTCESI, GUNLUK_YAZIM_BUTCESI), gun)
    .run();
  return meta.changes > 0;
}

const kapasite = () => yanit(503, { hata: 'kapasite' }, { 'Retry-After': '3600' });

async function dinlemeEkle(request, env, simdi) {
  const bayt = await govdeOku(request, GOVDE_SINIRI);
  if (bayt === null) return yanit(413, { hata: 'Gövde çok büyük' });
  let veri;
  try {
    veri = JSON.parse(new TextDecoder('utf-8', { fatal: true }).decode(bayt));
  } catch {
    return yanit(400, { hata: 'Geçersiz JSON' });
  }
  const id = veri && typeof veri === 'object' ? veri.sanatci : undefined;
  if (typeof id !== 'string' || !KANAL.test(id)) {
    return yanit(400, { hata: 'Geçersiz sanatçı kimliği' });
  }
  // Şarkı isteğe bağlıdır (eski istemciler yalnız sanatçı yollar); varsa 11 karakterlik video kimliği.
  const sarki = veri.sarki;
  if (sarki !== undefined && !sarkiKimligi(sarki)) {
    return yanit(400, { hata: 'Geçersiz şarkı kimliği' });
  }
  if (!(await butceHarca(env, simdi, sarki === undefined ? MALIYET_SANATCI : MALIYET_SARKI))) {
    return kapasite();
  }
  const gunluk = sayi(env.GUNLUK_SINIR, GUNLUK_SINIR);
  const ay = ayBul(simdi);
  const gun = gunBul(simdi);
  const sanatciIfade = env.DB
    .prepare(UPSERT)
    .bind(id, ay, gun, gunluk, sayi(env.GUNLUK_YENI_SANATCI, GUNLUK_YENI_SANATCI));
  if (sarki === undefined) {
    await sanatciIfade.run();
  } else {
    // Yeni şarkı kotası dolduğunda bile sanatçı dinlemesi sayılır.
    const sarkiIfade = env.DB.prepare(SARKI_UPSERT).bind(sarki, ay, gun, gunluk, sayi(env.GUNLUK_YENI_SARKI, GUNLUK_YENI_SARKI));
    await env.DB.batch([sanatciIfade, sarkiIfade]);
  }
  return yanit(204);
}

/** Geri bildirimi doğrular; geçerliyse {puan, metin, surum}, değilse null. */
export function geriBildirimDogrula(veri) {
  if (!veri || typeof veri !== 'object' || Array.isArray(veri)) return null;
  const { puan, metin, surum } = veri;
  if (!Number.isInteger(puan) || puan < 1 || puan > 5) return null;
  if (typeof surum !== 'string' || !SURUM.test(surum)) return null;
  if (metin !== undefined && metin !== null) {
    if (typeof metin !== 'string' || [...metin].length > METIN_SINIRI) return null;
  }
  return { puan, metin: (metin ?? '').trim(), surum };
}

/** Discord biçimlendirmesini ve maskeli bağlantıları etkisizleştirir (kullanıcı metni için). */
export function discordKacir(metin) {
  return metin.replace(/[\\*_~`|>[\]()#<@:]/g, '\\$&');
}

/** Saatlik küresel üst sınır içinde kalıyorsa Discord'a iletir; aksi halde yalnız saklanmış kalır. */
async function discordaIlet(env, simdi, fetcher, kayit) {
  if (!env.DISCORD_WEBHOOK) return;
  try {
    const saat = simdi.toISOString().slice(0, 13);
    const { meta } = await env.DB.prepare(HARCA)
      .bind(`discord:${saat}`, 1, sayi(env.DISCORD_SAATLIK, DISCORD_SAATLIK), gunBul(simdi))
      .run();
    if (meta.changes === 0) return;
    const metin = [...kayit.metin].slice(0, DISCORD_METIN).join('');
    const govde = {
      allowed_mentions: { parse: [] },
      embeds: [
        {
          title: 'Flowy geri bildirimi',
          description: metin ? discordKacir(metin) : '(metin yok)',
          fields: [
            { name: 'Puan', value: '★'.repeat(kayit.puan) + '☆'.repeat(5 - kayit.puan), inline: true },
            { name: 'Sürüm', value: kayit.surum, inline: true },
          ],
        },
      ],
    };
    await fetcher(env.DISCORD_WEBHOOK, {
      method: 'POST',
      headers: { 'Content-Type': 'application/json' },
      body: JSON.stringify(govde),
      signal: AbortSignal.timeout(3000),
    });
  } catch {
    /* iletim başarısızsa geri bildirim yine de kayıtlıdır */
  }
}

async function geriBildirimEkle(request, env, simdi, fetcher, ctx) {
  const bayt = await govdeOku(request, GERI_GOVDE_SINIRI);
  if (bayt === null) return yanit(413, { hata: 'Gövde çok büyük' });
  let veri;
  try {
    veri = JSON.parse(new TextDecoder('utf-8', { fatal: true }).decode(bayt));
  } catch {
    return yanit(400, { hata: 'Geçersiz JSON' });
  }
  const kayit = geriBildirimDogrula(veri);
  if (!kayit) return yanit(400, { hata: 'Geçersiz geri bildirim' });
  if (!(await butceHarca(env, simdi, MALIYET_GERI))) return kapasite();
  const tarih = simdi.toISOString();
  const yarin = gunBul(new Date(simdi.getTime() + 86_400_000));
  const { meta } = await env.DB.prepare(
    'INSERT INTO geri_bildirim (puan, metin, surum, tarih) SELECT ?1, ?2, ?3, ?4 ' +
      'WHERE (SELECT COUNT(*) FROM geri_bildirim WHERE tarih >= ?5 AND tarih < ?6) < ?7',
  )
    .bind(kayit.puan, kayit.metin, kayit.surum, tarih, gunBul(simdi), yarin, sayi(env.GUNLUK_GERI_BILDIRIM, GUNLUK_GERI_BILDIRIM))
    .run();
  if (meta.changes === 0) {
    return yanit(429, { hata: 'Bugünlük sınıra ulaşıldı' }, { 'Retry-After': '3600' });
  }
  // Yanıt Discord'u beklemez; iletim arka planda (waitUntil) yapılır.
  const iletim = discordaIlet(env, simdi, fetcher, kayit);
  if (ctx?.waitUntil) ctx.waitUntil(iletim);
  else await iletim;
  return yanit(204);
}

/** Şarkıların bu ay ve tüm zamanlar sayıları; hiç dinlenmemiş şarkı sonuçta yer almaz. */
async function sarkiSayilari(env, idler, ay) {
  const yer = idler.map((_, i) => `?${i + 2}`).join(', ');
  const { results } = await env.DB.prepare(
    'SELECT sarki, toplam, CASE WHEN ay = ?1 THEN ay_adet ELSE 0 END AS dinlenme ' +
      `FROM sarki_dinleme WHERE sarki IN (${yer})`,
  )
    .bind(ay, ...idler)
    .all();
  const harita = {};
  for (const satir of results ?? []) {
    harita[satir.sarki] = { dinlenme: Number(satir.dinlenme), toplam: Number(satir.toplam) };
  }
  return harita;
}

async function sarkiOku(id, env, simdi) {
  if (!sarkiKimligi(id)) return yanit(400, { hata: 'Geçersiz şarkı kimliği' });
  const ay = ayBul(simdi);
  const sayi = (await sarkiSayilari(env, [id], ay))[id] ?? { dinlenme: 0, toplam: 0 };
  return yanit(200, { ay, ...sayi }, { 'Cache-Control': 'public, max-age=300' });
}

async function sarkilarOku(url, env, simdi) {
  const ham = (url.searchParams.get('idler') ?? '').split(',').filter(Boolean);
  const idler = [...new Set(ham)];
  if (idler.length === 0 || idler.length > TOPLU_SINIR || !idler.every(sarkiKimligi)) {
    return yanit(400, { hata: 'Geçersiz şarkı listesi' });
  }
  const ay = ayBul(simdi);
  return yanit(200, { ay, sarkilar: await sarkiSayilari(env, idler, ay) }, {
    'Cache-Control': 'public, max-age=300',
  });
}

async function sanatciOku(id, env, simdi) {
  if (!KANAL.test(id)) return yanit(400, { hata: 'Geçersiz sanatçı kimliği' });
  const ay = ayBul(simdi);
  const satir = await env.DB.prepare(OKU).bind(id, ay).first();
  return yanit(200, { ay, dinlenme: satir ? Number(satir.adet) : 0 }, {
    'Cache-Control': 'public, max-age=300',
  });
}

export async function handle(request, env, simdi = new Date(), fetcher = globalThis.fetch, ctx = undefined) {
  const url = new URL(request.url);
  const { pathname } = url;
  // Birlikte dinle: /ac köprü sayfası ve /v1/oturum uçları (dosya sonundaki blok).
  const oturumYaniti = await oturumYonlendir(request, env, url, simdi);
  if (oturumYaniti) return oturumYaniti;
  const sanatci = /^\/v1\/sanatci\/([^/]+)$/.exec(pathname);
  const sarki = /^\/v1\/sarki\/([^/]+)$/.exec(pathname);
  let kural;
  if (pathname === '/v1/dinleme' || pathname === '/v1/geri-bildirim') kural = 'POST';
  else if (sanatci || sarki || pathname === '/v1/sarkilar') kural = 'GET';
  else return yanit(404, { hata: 'Bulunamadı' });

  if (request.method !== kural) {
    return yanit(405, { hata: 'Yöntem desteklenmiyor' }, { Allow: kural });
  }
  const jsonMu = (request.headers.get('Content-Type') ?? '').split(';')[0].trim().toLowerCase() === 'application/json';
  if (kural === 'POST' && !jsonMu) {
    return yanit(415, { hata: 'Content-Type application/json olmalı' });
  }
  const geri = pathname === '/v1/geri-bildirim';
  const sinir = await sinirDurumu(env, request, geri ? 'geri' : kural === 'POST' ? 'yaz' : 'oku');
  if (sinir === 'asildi') {
    return yanit(429, { hata: 'Çok fazla istek' }, { 'Retry-After': '60' });
  }
  if (sinir === 'ariza') {
    return yanit(503, { hata: 'Geçici olarak kullanılamıyor' }, { 'Retry-After': '60' });
  }
  try {
    if (geri) return await geriBildirimEkle(request, env, simdi, fetcher, ctx);
    if (kural === 'POST') return await dinlemeEkle(request, env, simdi);
    if (sarki) return await sarkiOku(sarki[1], env, simdi);
    if (pathname === '/v1/sarkilar') return await sarkilarOku(url, env, simdi);
    return await sanatciOku(sanatci[1], env, simdi);
  } catch {
    // Ayrıntı loglanmaz: istek bilgisi sızdırmamak için.
    return yanit(500, { hata: 'Sunucu hatası' });
  }
}

/**
 * Haftalık cron: eski dinleme geçmişini, geri bildirimi ve günlük kota/bütçe satırlarını budar.
 * `sarki_dinleme` budanmaz: "tüm zamanlar" toplamı kalıcıdır (büyümesi günlük yeni şarkı
 * kotasıyla sınırlıdır).
 */
export async function temizle(env, simdi = new Date()) {
  const sinir = new Date(Date.UTC(simdi.getUTCFullYear(), simdi.getUTCMonth() - 13, 1));
  const bugun = gunBul(simdi);
  const geriSiniri = new Date(simdi.getTime() - 180 * 86_400_000).toISOString();
  await env.DB.batch([
    env.DB.prepare('DELETE FROM dinleme WHERE ay < ?1').bind(ayBul(sinir)),
    env.DB.prepare('DELETE FROM geri_bildirim WHERE tarih < ?1').bind(geriSiniri),
    env.DB.prepare('DELETE FROM yeni_sarki_gunluk WHERE gun < ?1').bind(bugun),
    env.DB.prepare('DELETE FROM yeni_sanatci_gunluk WHERE gun < ?1').bind(bugun),
    env.DB.prepare('DELETE FROM butce WHERE gun < ?1').bind(bugun),
  ]);
}

export default {
  fetch(request, env, ctx) {
    return handle(request, env, new Date(), globalThis.fetch, ctx);
  },
  async scheduled(olay, env) {
    if (await oturumZamanlandi(olay, env)) return; // dakikalık birlikte dinle budaması
    await temizle(env);
  },
};

// ===================================================================================================
// BİRLİKTE DİNLE (dal discord-birlikte): canlı katman. Eski HTTP yoklama yolu (GET durum, GET dinleyen,
// konuk işareti) kaldırıldı; canlı durum OturumDO (Durable Object, WebSocket Hibernation API) üzerinden
// akar. D1 `dinleme_oturumu` tablosu şemasıyla birlikte korunur; yalnızca kimlik, yazma anahtarı özeti,
// konuk anahtarı özeti ve ömür sütunları için (oluşturma ve yetki) kullanılır. Eski migration dosyaları
// değiştirilmez.
//
// ÜCRETSİZ PLAN MATEMATİĞİ (Cloudflare belgeleri, 2026-12-13'te doğrulandı):
//  - Bir WebSocket bağlantısı kurmak 1 DO isteğidir. Gelen WebSocket mesajları 20:1 oranında faturalanır
//    (100 mesaj = 5 istek); giden mesajlar ve gelen protokol ping'leri ücretsizdir. setWebSocketAutoResponse
//    ile yanıtlanan ping/pong ne hibernasyonu uyandırır ne süre (duration) ücretlendirilir.
//  - Ücretsiz DO istek kotası günde 100.000: https://developers.cloudflare.com/durable-objects/platform/pricing/
//  - D1 satır yazımı ücretsiz plan: 100.000/gün (belge doğrulandı). Oluşturma başına en çok ~3 satır.
//  - DO depolama yazımı (SQLite satırı): son durum en çok 60 sn'de bir yazılır (6 saatte en çok 360).
// OTURUM BAŞINA GÜNLÜK BÜTÇE: ev sahibi OTURUM_GUNLUK_ISTEK (600), konuk OTURUM_MISAFIR_GUNLUK_ISTEK (200)
// ayrı sayaçlarda tutulur (konuklar ev sahibini düşüremez). Bütçe dolunca D1 satırı işaretlenir; sonraki
// yükseltme istekleri Worker'da 429 ile reddedilir ve DO'ya ulaşmaz. Küresel `do_oturum` kotası tüm
// oturumların toplam DO istek ve SQLite yazımını günlük 100.000 ücretsiz plan sınırının altında tutar.
//
// YETKİ: Ev sahibi anahtarı oluşturma POST'unda ve WS yükseltmesinde, konuk anahtarı davet sırrında gelir. Worker,
// WebSocket yükseltmesini D1'deki sabit zamanlı özet karşılaştırmasıyla doğrular; yetkisiz ve Origin taşıyan
// istekler DO'ya hiç ulaşmaz. Rol (host|misafir) ve tuzlu IP özeti Worker tarafından `X-Rol`/`X-Ip` başlığıyla
// verilir; istemci başlıkları DO'ya iletilmez. Konuklar yalnızca okur; ping dışı çerçeve soketi 1008 ile kapatır.
//
// PROTOKOL (tek WebSocket, JSON metin çerçeveleri; taşıma bağımsız, her uç `/v1/oturum/<id>/canli`):
//   sunucu -> istemci: {"tip":"hos_geldin","rol","durum"|null,"simdi"}
//                      {"tip":"durum","sarki","konum","caliyor","zaman","simdi"}  (zaman = sunucu alım anı)
//                      {"tip":"ev","kod":"ev_kapandi"} | {"tip":"hata","kod":"biçim"}
//   ev sahibi -> sunucu: {"tip":"durum","sarki","konum","caliyor"}   (değişimde ve en çok 60 sn'de bir)
//   ping/pong: "ping" metni otomatik yanıtlanır ("pong"); DO'ya ulaşmaz.
//   Kapanış kodları: 1009 boyut, 1008 hız/yetki, 4001 yeni ev sahibi tarafından değiştirildi, 4003 süre doldu, 4029 kota.
//
// SINIRLAR: ömür OTURUM_OMUR (6 sa, 24 sa mezar koruması); konuk üst sınırı MISAFIR_SINIRI (20, IP başına 2);
// ev sahibi mesaj hızı CANLI_HIZ (30/dk, yeniden bağlanmada korunur); IP+oturum+rol bağlantı hızı 6/dk;
// mesaj boyutu CANLI_MESAJ_AZAMI (384 UTF-8 bayt). Yeni oturum kimliği IP başına günde OTURUM_YENI_IP_GUNLUK (20);
// küresel D1 (`oturum`) ve DO (`do_oturum`) bütçeleri oluşturmayı sınırlar. IP_TUZU yoksa ve YEREL_GELISTIRME '1'
// değilse uçlar 503 döner (kapalı başarısızlık).

const OTURUM_KOVA_BAGLAMA = {
  oturumOku: 'SINIR_OTURUM_OKU', oturumYaz: 'SINIR_OTURUM_YAZ', oturumKimlik: 'SINIR_OTURUM_KIMLIK',
};
const OTURUM_ID = /^[a-f0-9]{32}$/;
/** Oluşturulmasından itibaren bir oturumun en uzun ömrü. */
/** Konumun sunucuda yeniden yazılması için en uzun aralık (ms); parça/durum değişimi bunu beklemez. */
/** Oturum başına günlük DO istek bütçesi (bağlantı + ev sahibi mesajı, 20:1 indirimi yok: üst sınır). Tüm oturumların kotanın %2'si (2000/100000). */
const AZAMI_KONUM = 86_400_000;
const OTURUM_GOVDE = 384;
const OTURUM_BASLIK = { 'Cache-Control': 'no-store' };
const INDIR_URL = 'https://github.com/alperensu/flowy/releases/latest';

/**
 * Çalışma zamanına bağlı nesneler için dikişler. Node testlerinde WebSocketPair ve 101 yanıtı yoktur;
 * testler bu nesneyi değiştirir. Üretimde varsayılanlar kullanılır.
 */

function uygulamaAc(url) {
  const tur = url.searchParams.get('t');
  const id = url.searchParams.get('id');
  const gecerli = id && (
    (tur === 'sarki' && sarkiKimligi(id)) ||
    (tur === 'sanatci' && id.length === 24 && KANAL.test(id)) ||
    (tur === 'album' && /^MPREb_[A-Za-z0-9_-]{1,64}$/u.test(id) && !/\s/u.test(id))
  );
  if (!gecerli || url.searchParams.size !== 2) return yanit(400, { hata: 'Geçersiz Flowy bağlantısı' });
  const hedef = `flowy://${tur}/${id}`;
  const nonce = crypto.randomUUID().replaceAll('-', '');
  return new Response(`<!doctype html>
<html lang="tr"><meta charset="utf-8"><meta name="viewport" content="width=device-width, initial-scale=1">
<title>Flowy’yi aç</title><main><h1>Flowy’yi aç</h1>
<p><a href="${hedef}">Flowy’de aç</a></p>
<p id="indir" hidden>Flowy açılmadıysa <a href="${INDIR_URL}">Flowy'yi indir</a>.</p>
<noscript><p><a href="${INDIR_URL}">Flowy'yi indir</a></p></noscript></main>
<script nonce="${nonce}">
  const fallback = setTimeout(() => { document.getElementById('indir').hidden = false; }, 1500);
  document.addEventListener('visibilitychange', () => {
    if (document.hidden) clearTimeout(fallback);
    else document.getElementById('indir').hidden = false;
  });
  location.href = ${JSON.stringify(hedef)};
</script></html>`, {
    headers: {
      'Content-Type': 'text/html; charset=utf-8',
      'Content-Security-Policy': `default-src 'none'; script-src 'nonce-${nonce}'; base-uri 'none'; form-action 'none'; frame-ancestors 'none'`,
      'Referrer-Policy': 'no-referrer',
      'X-Content-Type-Options': 'nosniff',
      ...OTURUM_BASLIK,
    },
  });
}

const UTF8 = new TextEncoder();
const onaltilik = (bayt) => Array.from(new Uint8Array(bayt), (b) => b.toString(16).padStart(2, '0')).join('');
const ozet = async (metin) => onaltilik(await crypto.subtle.digest('SHA-256', UTF8.encode(metin)));

/** İki özet dizgesini sabit zamanlı karşılaştırır (workerd timingSafeEqual, Node'da XOR yedekli). */
function esitOzet(a, b) {
  if (typeof a !== 'string' || typeof b !== 'string' || a.length !== b.length) return false;
  const ba = UTF8.encode(a);
  const bb = UTF8.encode(b);
  if (typeof crypto.subtle?.timingSafeEqual === 'function') {
    return crypto.subtle.timingSafeEqual(ba, bb);
  }
  let fark = 0;
  for (let i = 0; i < ba.length; i++) fark |= ba[i] ^ bb[i];
  return fark === 0;
}

/** İzole içi ucuz yeniden bağlanma hız denetimi: DO çağrısından önce IP+oturum+rol başına sınırlar. */
function canliBaglantiHizDenetle(id, rol, ip, simdi) {
  const harita = seam.baglantiHiz;
  if (harita.size >= 2000) {
    for (const [k, v] of harita) {
      if (simdi - v.pencere >= 60_000) harita.delete(k);
    }
    while (harita.size >= 2000) {
      harita.delete(harita.keys().next().value);
    }
  }
  const anahtar = `${id}:${rol}:${ip}`;
  const kayit = harita.get(anahtar);
  const guncel = kayit && simdi - kayit.pencere < 60_000
    ? { pencere: kayit.pencere, adet: kayit.adet + 1 }
    : { pencere: simdi, adet: 1 };
  harita.set(anahtar, guncel);
  return guncel.adet <= CANLI_BAGLANTI_IP_HIZ;
}

/** Oturum hız sınırı. `anahtar` verilmezse istek IP'si; bağlama yoksa ya da bozuksa kapalı (yalnız yerelde açık). */
async function oturumSiniri(env, request, kova, anahtar) {
  const baglama = env[OTURUM_KOVA_BAGLAMA[kova]];
  if (!baglama) return env.YEREL_GELISTIRME === '1' ? 'tamam' : 'ariza';
  const kimlik = anahtar ?? (request.headers.get('CF-Connecting-IP') || 'bilinmiyor');
  try {
    const { success } = await baglama.limit({ key: `${kova}:${kimlik}` });
    return success ? 'tamam' : 'asildi';
  } catch {
    return 'ariza';
  }
}

const sinirYaniti = (sinir) => sinir === 'asildi'
  ? yanit(429, { hata: 'Çok fazla istek' }, { 'Retry-After': '60', ...OTURUM_BASLIK })
  : yanit(503, { hata: 'Geçici olarak kullanılamıyor' }, { 'Retry-After': '60', ...OTURUM_BASLIK });

const gunAnahtari = (kova, gun) => `${kova}:${gun}`;

/** Bağlama başına IP özeti (tuzlu, kısaltılmış). Ham IP döndürülmez. */
async function ipOzeti(env, simdi, request) {
  const ip = request.headers.get('CF-Connecting-IP') || 'bilinmiyor';
  return (await ozet(`${env.IP_TUZU ?? ''}|${gunBul(new Date(simdi))}|${ip}`)).slice(0, 16);
}

/**
 * Kalemleri sırayla harcar: önce bağlama kotaları (IP, yeni IP), en sonda küresel bütçe. Küresel bütçe
 * başta salt okunur denetlenir (doluysa hiçbir kota harcanmaz). Biri dolarsa önceki harcamalar geri
 * alınır. Dönüş: null (tamam), 'oturum' (küresel bütçe dolu) ya da dolan kotanın kova adı.
 */
async function harcaSirali(env, simdi, kalemler) {
  const gun = gunBul(new Date(simdi));
  // Küresel bütçeleri (IP dışı) başta salt okunur denetle: biri doluysa hiçbir kota harcanmaz.
  for (const k of kalemler) {
    if (k.kova.startsWith('yeniip:')) continue;
    const dolu = await env.DB.prepare('SELECT adet FROM butce WHERE anahtar = ?1')
      .bind(gunAnahtari(k.kova, gun)).first();
    if (Number(dolu?.adet ?? 0) + k.maliyet > k.limit) return k.kova;
  }
  const alinan = [];
  for (const k of kalemler) {
    const { meta } = await env.DB.prepare(HARCA)
      .bind(gunAnahtari(k.kova, gun), k.maliyet, k.limit, gun).run();
    if (meta.changes === 0) {
      for (const a of alinan) {
        await env.DB.prepare('UPDATE butce SET adet = adet - ?2 WHERE anahtar = ?1')
          .bind(gunAnahtari(a.kova, gun), a.maliyet).run();
      }
      return k.kova;
    }
    alinan.push(k);
  }
  return null;
}

/** Dolan kovaya göre yanıt: küresel bütçe kapasite (503), bağlama kotası 429. */
function kotaYaniti(dolan) {
  if (dolan === 'oturum' || dolan === 'do_oturum') {
    return yanit(503, { hata: 'kapasite' }, { 'Retry-After': '3600', ...OTURUM_BASLIK });
  }
  const yeni = dolan.startsWith('yeniip:');
  return yanit(429, { hata: yeni ? 'Bugünlük yeni oturum sınırına ulaşıldı' : 'Bugünlük yazma sınırına ulaşıldı' },
    { 'Retry-After': '3600', ...OTURUM_BASLIK });
}

/** /ac ve /v1/oturum isteklerini işler; başka bir yol için null döner (handle devam eder). */
export async function oturumYonlendir(request, env, url, simdi) {
  const { pathname } = url;
  if (pathname === '/ac') {
    return request.method === 'GET' ? uygulamaAc(url)
      : yanit(405, { hata: 'Yöntem desteklenmiyor' }, { Allow: 'GET' });
  }
  const eslesme = /^\/v1\/oturum\/([^/]+?)(\/canli)?$/.exec(pathname);
  if (!eslesme) return null;
  const [, id, canli] = eslesme;
  if (!OTURUM_ID.test(id)) return yanit(400, { hata: 'Geçersiz oturum kimliği' }, OTURUM_BASLIK);
  // Kapalı başarısızlık: IP özeti için tuz gerekir; tuzsuz üretimde oturum uçları hiç çalışmaz.
  if (!env.IP_TUZU && env.YEREL_GELISTIRME !== '1') {
    return yanit(503, { hata: 'Geçici olarak kullanılamıyor' }, { 'Retry-After': '60', ...OTURUM_BASLIK });
  }
  try {
    const zaman = simdi.getTime();
    if (canli) return await canliBaglan(request, env, id, zaman);
    return await oturumOlustur(request, env, id, zaman);
  } catch {
    return yanit(500, { hata: 'Sunucu hatası' }, OTURUM_BASLIK);
  }
}

/**
 * Oturum oluşturma (POST /v1/oturum/<id>, gövde {"konuk":"<32 hex>"}, Bearer ev sahibi anahtarı).
 * Yalnız yeni kimlikte satır yazar; mevcut satır için aynı anahtarla 204 (idempotent), farklı anahtarla 403.
 */
async function oturumOlustur(request, env, id, simdi) {
  if (request.method !== 'POST') {
    return yanit(405, { hata: 'Yöntem desteklenmiyor' }, { Allow: 'POST', ...OTURUM_BASLIK });
  }
  const jsonMu = (request.headers.get('Content-Type') ?? '').split(';')[0].trim().toLowerCase() === 'application/json';
  if (!jsonMu) return yanit(415, { hata: 'Content-Type application/json olmalı' }, OTURUM_BASLIK);
  const sinir = await oturumSiniri(env, request, 'oturumYaz');
  if (sinir !== 'tamam') return sinirYaniti(sinir);
  const yetki = /^Bearer ([a-f0-9]{32})$/.exec(request.headers.get('Authorization') ?? '');
  if (!yetki) return yanit(401, { hata: 'Oturum anahtarı gerekli' }, OTURUM_BASLIK);
  const bayt = await govdeOku(request, OTURUM_GOVDE);
  if (!bayt) return yanit(413, { hata: 'Gövde çok büyük' }, OTURUM_BASLIK);
  let veri;
  try {
    veri = JSON.parse(new TextDecoder('utf-8', { fatal: true }).decode(bayt));
  } catch {
    return yanit(400, { hata: 'Geçersiz JSON' }, OTURUM_BASLIK);
  }
  const konukHam = veri?.konuk;
  if (!veri || typeof veri !== 'object' || Object.keys(veri).length !== 1 ||
    typeof konukHam !== 'string' || !OTURUM_ID.test(konukHam) || konukHam === yetki[1]) {
    return yanit(400, { hata: 'Geçersiz oturum' }, OTURUM_BASLIK);
  }
  const [anahtar, konuk] = await Promise.all([ozet(yetki[1]), ozet(konukHam)]);
  const satir = await env.DB.prepare('SELECT anahtar, konuk, bitis FROM dinleme_oturumu WHERE id = ?1')
    .bind(id).first();
  if (satir) {
    return esitOzet(satir.anahtar, anahtar) && esitOzet(satir.konuk, konuk) && satir.bitis > simdi
      ? yanit(204, null, OTURUM_BASLIK)
      : yanit(403, { hata: 'Oturum yazılamadı' }, OTURUM_BASLIK);
  }
  const ip = await ipOzeti(env, simdi, request);
  const dolan = await harcaSirali(env, simdi, [
    { kova: `yeniip:${ip}`, maliyet: 1, limit: sayi(env.OTURUM_YENI_IP_GUNLUK, OTURUM_YENI_IP_GUNLUK) },
    { kova: 'do_oturum', maliyet: 1, limit: sayi(env.OTURUM_GUNLUK_OTURUM, OTURUM_GUNLUK_OTURUM) },
    { kova: 'oturum', maliyet: MALIYET_YENI, limit: sayi(env.OTURUM_YAZIM_BUTCESI, OTURUM_YAZIM_BUTCESI) },
  ]);
  if (dolan) return kotaYaniti(dolan);
  const { meta } = await env.DB.prepare(
    'INSERT OR IGNORE INTO dinleme_oturumu (id, anahtar, sarki, konum, caliyor, zaman, bitis, okuma, konuk, acilis, gun, gun_yazim) ' +
    'VALUES (?1, ?2, NULL, 0, 0, ?3, ?4, 0, ?5, ?3, ?6, 0)',
  ).bind(id, anahtar, simdi, simdi + OTURUM_OMUR, konuk, gunBul(new Date(simdi))).run();
  return meta.changes === 1 ? yanit(204, null, OTURUM_BASLIK) : yanit(403, { hata: 'Oturum yazılamadı' }, OTURUM_BASLIK);
}

/**
 * Canlı bağlantı (GET /v1/oturum/<id>/canli, Upgrade: websocket). Sıra: yöntem, yükseltme ve Origin ->
 * IP hız sınırı -> D1 yetki ve bütçe bayrağı denetimi (yetkisiz ya da bütçesi dolmuş istek DO'ya ulaşmaz) ->
 * rol kapsamlı oturum hız sınırı + IP/oturum yeniden bağlanma hızı -> gün devri küresel DO kotası -> DO.
 */
async function canliBaglan(request, env, id, simdi) {
  if (request.method !== 'GET') return yanit(405, { hata: 'Yöntem desteklenmiyor' }, { Allow: 'GET', ...OTURUM_BASLIK });
  if ((request.headers.get('Upgrade') ?? '').toLowerCase() !== 'websocket') {
    return yanit(426, { hata: 'WebSocket bekleniyor' }, { Upgrade: 'websocket', ...OTURUM_BASLIK });
  }
  // Yalnız yerel uygulama bağlanır; tarayıcı Origin başlığı taşıyan CSWSH denemeleri reddedilir.
  if (request.headers.has('Origin')) {
    return yanit(403, { hata: 'Oturum okunamadı' }, OTURUM_BASLIK);
  }
  const sinir = await oturumSiniri(env, request, 'oturumOku');
  if (sinir !== 'tamam') return sinirYaniti(sinir);
  const yetki = /^Bearer ([a-f0-9]{32})$/.exec(request.headers.get('Authorization') ?? '');
  if (!yetki) return yanit(401, { hata: 'Oturum anahtarı gerekli' }, OTURUM_BASLIK);
  const satir = await env.DB.prepare('SELECT anahtar, konuk, bitis, gun, gun_yazim FROM dinleme_oturumu WHERE id = ?1')
    .bind(id).first();
  if (!satir || satir.bitis <= simdi) return yanit(404, { hata: 'Oturum sona erdi' }, OTURUM_BASLIK);
  const karma = await ozet(yetki[1]);
  let rol = null;
  if (esitOzet(karma, satir.anahtar)) rol = 'host';
  else if (esitOzet(karma, satir.konuk)) rol = 'misafir';
  if (!rol) return yanit(403, { hata: 'Oturum okunamadı' }, OTURUM_BASLIK);
  const bugun = gunBul(new Date(simdi));
  const rolBiti = rol === 'host' ? 1 : 2;
  // Bütçesi dolduğu işaretlenen oturum/rol DO'ya hiç gönderilmeden Worker'da reddedilir.
  if (satir.gun === bugun && (Number(satir.gun_yazim) & rolBiti)) {
    return yanit(429, { hata: 'Günlük istek sınırına ulaşıldı' }, { 'Retry-After': '3600', ...OTURUM_BASLIK });
  }
  // Rol kapsamlı kimlik hızı: konuk akını ev sahibinin yeniden bağlanmasını engelleyemez.
  const kimlik = await oturumSiniri(env, request, 'oturumKimlik', `${id}:${rol}`);
  if (kimlik !== 'tamam') return sinirYaniti(kimlik);
  const ip = await ipOzeti(env, simdi, request);
  if (!canliBaglantiHizDenetle(id, rol, ip, simdi)) {
    return yanit(429, { hata: 'Çok fazla bağlantı denemesi' }, { 'Retry-After': '60', ...OTURUM_BASLIK });
  }
  // Gece yarısı devrinden sonra ilk bağlantıda yeni UTC gününün küresel DO kotası ayrılır.
  if (satir.gun !== bugun) {
    const { meta } = await env.DB.prepare(HARCA)
      .bind(gunAnahtari('do_oturum', bugun), 1, sayi(env.OTURUM_GUNLUK_OTURUM, OTURUM_GUNLUK_OTURUM), bugun)
      .run();
    if (meta.changes === 0) return kotaYaniti('do_oturum');
    const guncelle = await env.DB.prepare(
      'UPDATE dinleme_oturumu SET gun = ?2, gun_yazim = 0 WHERE id = ?1 AND gun != ?2',
    ).bind(id, bugun).run();
    if (guncelle.meta.changes === 0) {
      await env.DB.prepare('UPDATE butce SET adet = adet - 1 WHERE anahtar = ?1')
        .bind(gunAnahtari('do_oturum', bugun)).run();
    }
  }
  if (!env.OTURUM) return yanit(503, { hata: 'Geçici olarak kullanılamıyor' }, OTURUM_BASLIK);
  const stub = env.OTURUM.get(env.OTURUM.idFromName(id));
  // İstemci başlıkları (Authorization dahil) iletilmez; DO yalnızca Worker'ın koyduğu bu başlıklara güvenir.
  const res = await stub.fetch(new Request('https://oturum.iç/canli', {
    headers: { Upgrade: 'websocket', 'X-Rol': rol, 'X-Bitis': String(satir.bitis), 'X-Ip': ip },
  }));
  if (res.status === 429 && res.headers.get('X-Butce-Bitti') === '1') {
    const bit = rol === 'host' ? 3 : 2;
    await env.DB.prepare(
      'UPDATE dinleme_oturumu SET gun_yazim = CASE WHEN gun = ?2 THEN (gun_yazim | ?3) ELSE ?3 END, gun = ?2 WHERE id = ?1',
    ).bind(id, bugun, bit).run();
    return yanit(429, { hata: 'Günlük istek sınırına ulaşıldı' }, { 'Retry-After': '3600', ...OTURUM_BASLIK });
  }
  return res;
}

/** Canlı durum çerçevesi: tam olarak bu alanlar, değerler sınırlı. */
export function canliDurumGecerli(veri) {
  return Boolean(veri) && typeof veri === 'object' && !Array.isArray(veri) &&
    Object.keys(veri).length === 4 && veri.tip === 'durum' &&
    sarkiKimligi(veri.sarki) && Number.isSafeInteger(veri.konum) &&
    veri.konum >= 0 && veri.konum <= AZAMI_KONUM && typeof veri.caliyor === 'boolean';
}

/**
 * Oturum Durable Object'i (Hibernation API). Bir oturum = bir örnek (idFromName(oturumKimligi)).
 * Hibernasyonda bellek silinir: rol ve hız penceresi WebSocket ekinde (serializeAttachment), son durum
 * depolamada; her uyanmada `durumYukle` depolamadan okur. Alarm bitişte tüm soketleri kapatır ve veriyi siler.
 */
export class OturumDO {
  constructor(ctx, env) {
    this.ctx = ctx;
    this.env = env;
    this.durum = null;
    this.yuklendi = false;
    this.sayac = null;
    this.misafirSayac = null;
    this.hostHiz = null;
    this.baglantiHiz = null;
    seam.otomatikYanit(ctx);
  }

  /** Soketi hata fırlatmadan kapatır. */
  guvenliKapat(ws, kod, neden) {
    try {
      ws.close(kod, neden);
    } catch {
      // Zaten kapalı soket: yok say.
    }
  }

  /** Tek sokete güvenli gönderim: açık değilse ya da hata verirse soketi kapatıp düşürür. */
  guvenliGonder(ws, metin) {
    if (ws.readyState !== 1) {
      this.guvenliKapat(ws, 1011, 'kapalı');
      return false;
    }
    try {
      ws.send(metin);
      return true;
    } catch {
      this.guvenliKapat(ws, 1011, 'gönderim hatası');
      return false;
    }
  }

  /** Tüm misafirlere güvenli yayın: bozuk soket düşürülür, kalanlara teslim sürer. */
  misafirlereYayinla(metin) {
    for (const misafir of this.ctx.getWebSockets('misafir')) {
      this.guvenliGonder(misafir, metin);
    }
  }

  /**
   * Rol bazlı günlük istek sayacı: ev sahibi ve konuk bütçeleri ayrıdır, konuklar ev sahibini
   * kapatamaz. Eşzamanlı olayların arasına bekleme girmeden dilim ayırır ve kesin sayıyı eklerde taşır.
   */
  istekHarca(rol = 'host') {
    const gun = gunBul(new Date());
    const kvAnahtar = rol === 'host' ? 'istek' : 'misafir_istek';
    const alan = rol === 'host' ? 'sayac' : 'misafirSayac';
    const ekAlan = rol === 'host' ? 'istek' : 'misafirIstek';
    const limit = rol === 'host' ? OTURUM_GUNLUK_ISTEK : OTURUM_MISAFIR_GUNLUK_ISTEK;
    const soketler = this.ctx.getWebSockets().filter((ws) => ws.readyState === 1);
    if (!this[alan]) {
      const kayit = this.ctx.storage.kv.get(kvAnahtar);
      if (kayit?.gun === gun) {
        // Eski kayıtlarda adet kesin değerdir. Yeni kayıtlarda SQLite üst sınırı,
        // açık soketler ise o aralıkta harcanan kesin adedi taşır.
        const ust = kayit.ust ?? kayit.adet;
        const adetler = soketler.map((ws) => ws.deserializeAttachment()?.[ekAlan])
          .filter((ek) => ek?.gun === gun && ek.ust === ust)
          .map((ek) => ek.adet);
        this[alan] = { gun, ust, adet: adetler.length ? Math.max(...adetler) : ust };
      }
    }
    if (this[alan]?.gun !== gun) this[alan] = { gun, ust: 0, adet: 0 };
    const { adet, ust } = this[alan];
    if (adet >= limit) return false;
    if (adet === ust) {
      const yeniUst = Math.min(adet + ISTEK_KAYIT_ADIMI, limit);
      // Bir sonraki dilim kullanılmadan önce ayrılır. Soket kalmadan örnek kaybolursa
      // son dilim harcanmış sayılır; kopup bağlanmak bütçeyi geri vermez.
      this.ctx.storage.kv.put(kvAnahtar, { gun, ust: yeniUst });
      this[alan].ust = yeniUst;
    }
    this[alan].adet += 1;
    for (const ws of soketler) {
      ws.serializeAttachment({ ...ws.deserializeAttachment(), [ekAlan]: this[alan] });
    }
    return true;
  }

  /** Bütçe dolunca hedef soketleri kapatır (etiket verilmezse tüm soketler). */
  butceKapat(kod, neden, etiket = undefined) {
    for (const soket of this.ctx.getWebSockets(etiket)) {
      this.guvenliKapat(soket, kod, neden);
    }
  }

  /** Aynı oturumda IP+rol başına dakikalık yeniden bağlanma sınırını hibernasyonda da korur. */
  baglantiHizDenetle(rol, ip, simdi) {
    if (!ip) return true;
    const anahtar = `${rol}:${ip}`;
    if (!this.baglantiHiz) {
      this.baglantiHiz = this.ctx.storage.kv.get('baglanti') ?? {};
    }
    for (const [k, v] of Object.entries(this.baglantiHiz)) {
      if (simdi - v.pencere >= 60_000) delete this.baglantiHiz[k];
    }
    const kayit = this.baglantiHiz[anahtar];
    const guncel = kayit && simdi - kayit.pencere < 60_000
      ? { pencere: kayit.pencere, adet: kayit.adet + 1 }
      : { pencere: simdi, adet: 1 };
    this.baglantiHiz[anahtar] = guncel;
    this.ctx.storage.kv.put('baglanti', this.baglantiHiz);
    return guncel.adet <= CANLI_BAGLANTI_IP_HIZ;
  }

  /** Ev sahibinin etkin 60 sn'lik hız penceresini yeniden bağlanmada geri yükler. */
  hostHizOku(simdi) {
    const adaylar = [];
    if (this.hostHiz) adaylar.push(this.hostHiz);
    const kayit = this.ctx.storage.kv.get('hiz');
    if (kayit) adaylar.push(kayit);
    for (const eski of this.ctx.getWebSockets('host')) {
      const ek = eski.deserializeAttachment();
      if (ek?.pencere) adaylar.push({ pencere: ek.pencere, adet: ek.adet ?? 0 });
    }
    let enIyi = { pencere: 0, adet: 0 };
    for (const a of adaylar) {
      if (simdi - a.pencere < 60_000 && a.adet > enIyi.adet) {
        enIyi = { pencere: a.pencere, adet: a.adet };
      }
    }
    this.hostHiz = enIyi;
    return enIyi;
  }

  /** Ev sahibi ayrılırken ya da hız sınırına çarparken etkin pencereyi kalıcılar. */
  hostHizSakla(ek) {
    if (ek.rol !== 'host' || !ek.adet || Date.now() - ek.pencere >= 60_000) return;
    this.hostHiz = { pencere: ek.pencere, adet: ek.adet };
    this.ctx.storage.kv.put('hiz', this.hostHiz);
  }

  durumYukle() {
    if (this.yuklendi) return;
    const kayit = this.ctx.storage.kv.get('durum');
    this.durum = this.ctx.getWebSockets('host').find((ws) => ws.readyState === 1)
      ?.deserializeAttachment()?.durum ?? kayit ?? null;
    this.yuklendi = true;
  }

  async fetch(request) {
    const rol = request.headers.get('X-Rol');
    const bitisIstek = Number(request.headers.get('X-Bitis'));
    const ip = request.headers.get('X-Ip') ?? '';
    const simdi = Date.now();
    if ((rol !== 'host' && rol !== 'misafir') || !Number.isSafeInteger(bitisIstek) ||
      bitisIstek > simdi + OTURUM_OMUR) {
      return yanit(400, { hata: 'Geçersiz istek' }, OTURUM_BASLIK);
    }
    if (!this.istekHarca(rol)) {
      if (rol === 'host') this.butceKapat(4029, 'günlük kota');
      return yanit(
        429,
        { hata: 'Günlük istek sınırına ulaşıldı' },
        { 'Retry-After': '3600', 'X-Butce-Bitti': '1', ...OTURUM_BASLIK },
      );
    }
    const kayitliBitis = this.ctx.storage.kv.get('bitis');
    const bitis = kayitliBitis ?? bitisIstek;
    if (simdi >= bitis) return yanit(410, { hata: 'Oturum sona erdi' }, OTURUM_BASLIK);
    if (kayitliBitis === undefined) {
      this.ctx.storage.kv.put('bitis', bitis);
      await this.ctx.storage.setAlarm(bitis);
    }
    if (!this.baglantiHizDenetle(rol, ip, simdi)) {
      return yanit(429, { hata: 'Çok fazla bağlantı denemesi' }, { 'Retry-After': '60', ...OTURUM_BASLIK });
    }
    this.durumYukle();
    let hiz = { pencere: 0, adet: 0 };
    if (rol === 'host') {
      hiz = this.hostHizOku(simdi);
      // Yeni ev sahibi eskisini değiştirir (yeniden bağlanma); eski soketin kapanışı konukları etkilemez.
      for (const eski of this.ctx.getWebSockets('host')) this.guvenliKapat(eski, 4001, 'yenilendi');
    } else {
      const acikMisafirler = this.ctx.getWebSockets('misafir').filter((ws) => ws.readyState === 1);
      if (ip && acikMisafirler.filter((ws) => ws.deserializeAttachment()?.ip === ip).length >= MISAFIR_IP_SINIRI) {
        return yanit(429, { hata: 'Çok fazla eşzamanlı bağlantı' }, { 'Retry-After': '60', ...OTURUM_BASLIK });
      }
      if (acikMisafirler.length >= MISAFIR_SINIRI) {
        return yanit(503, { hata: 'dolu' }, OTURUM_BASLIK);
      }
    }
    const [istemci, sunucu] = Object.values(seam.ciftYarat());
    this.ctx.acceptWebSocket(sunucu, [rol]);
    sunucu.serializeAttachment({
      rol,
      ip,
      pencere: hiz.pencere,
      adet: hiz.adet,
      ...(this.sayac ? { istek: this.sayac } : {}),
      ...(this.misafirSayac ? { misafirIstek: this.misafirSayac } : {}),
      ...(rol === 'host' ? { durum: this.durum } : {}),
    });
    const evVar = this.ctx.getWebSockets('host').some((ws) => ws.readyState === 1);
    this.guvenliGonder(sunucu, JSON.stringify({
      tip: 'hos_geldin', rol, durum: evVar ? this.durum : null, simdi: Date.now(),
    }));
    return seam.yukseltmeYaniti(istemci);
  }

  webSocketMessage(ws, mesaj) {
    if (ws.readyState !== 1) return;
    const rol = ws.deserializeAttachment()?.rol;
    // Konuklar yalnız dinler: ping yok sayılır, diğer her çerçeve durumu etkilemeden soketi 1008 ile kapatır.
    if (rol !== 'host') {
      if (mesaj === 'ping') return;
      this.istekHarca('misafir');
      this.guvenliKapat(ws, 1008, 'yetkisiz');
      return;
    }
    if (!this.istekHarca('host')) {
      this.butceKapat(4029, 'günlük kota');
      return;
    }
    if (typeof mesaj !== 'string' || UTF8.encode(mesaj).byteLength > CANLI_MESAJ_AZAMI) {
      this.guvenliKapat(ws, 1009, 'boyut');
      return;
    }
    const ek = ws.deserializeAttachment() ?? {};
    const simdi = Date.now();
    if (simdi - ek.pencere >= 60_000) {
      ek.pencere = simdi;
      ek.adet = 0;
    }
    ek.adet += 1;
    this.hostHiz = { pencere: ek.pencere, adet: ek.adet };
    ws.serializeAttachment(ek);
    if (ek.adet > CANLI_HIZ) {
      this.ctx.storage.kv.put('hiz', this.hostHiz);
      this.guvenliKapat(ws, 1008, 'hız');
      return;
    }
    let veri;
    try {
      veri = JSON.parse(mesaj);
    } catch {
      this.guvenliGonder(ws, JSON.stringify({ tip: 'hata', kod: 'biçim' }));
      return;
    }
    if (!canliDurumGecerli(veri)) {
      this.guvenliGonder(ws, JSON.stringify({ tip: 'hata', kod: 'biçim' }));
      return;
    }
    this.durumYukle();
    const onceki = this.durum;
    // Her durum hemen yayınlanır; açık ev sahibinin eki son durumu hibernasyonda taşır.
    // SQLite yazımı, parça ve oynatma değişimleri dahil, dakikada bir ile sınırlıdır.
    const yaz = !onceki || simdi - onceki.kayit >= KONUM_KAYIT_ARALIK;
    const yeni = {
      sarki: veri.sarki,
      konum: veri.konum,
      caliyor: veri.caliyor,
      zaman: simdi,
      kayit: yaz ? simdi : onceki.kayit,
    };
    this.durum = yeni;
    ws.serializeAttachment({ ...ws.deserializeAttachment(), durum: yeni });
    if (yaz) this.ctx.storage.kv.put('durum', yeni);
    const giden = JSON.stringify({
      tip: 'durum', sarki: yeni.sarki, konum: yeni.konum, caliyor: yeni.caliyor, zaman: yeni.zaman, simdi,
    });
    this.misafirlereYayinla(giden);
  }

  async webSocketClose(ws, code, reason) {
    const ek = ws.deserializeAttachment() ?? {};
    const gecerliKod = typeof code === 'number' && (code === 1000 || (code >= 3000 && code <= 4999)) ? code : 1000;
    // Hibernatable soketlerde kapanış el sıkışmasını tamamlamak için her dalda ws.close() çağrılır.
    this.guvenliKapat(ws, gecerliKod, typeof reason === 'string' ? reason : '');
    if (ek.rol !== 'host') return;
    this.hostHizSakla(ek);
    if (this.ctx.getWebSockets('host').some((s) => s !== ws && s.readyState === 1)) return;
    this.misafirlereYayinla(JSON.stringify({ tip: 'ev', kod: 'ev_kapandi' }));
  }

  async webSocketError(ws) {
    const ek = ws.deserializeAttachment() ?? {};
    this.hostHizSakla(ek);
    this.guvenliKapat(ws, 1011, 'hata');
  }

  async alarm() {
    this.butceKapat(4003, 'süre doldu');
    await this.ctx.storage.deleteAll();
    this.durum = null;
    this.sayac = null;
    this.misafirSayac = null;
    this.hostHiz = null;
    this.baglantiHiz = null;
    this.yuklendi = true;
  }
}

/**
 * Dakikalık cron yönlendiricisi: her dakika D1 taraması yapmaz.
 *  - Her 15 dakikada bir (:00, :15, :30, :45): mezar süresini aşan bitmiş oturumları indeksli siler.
 *  - Günde bir kez (00:00 UTC): dünün oturum/IP bütçe sayaçlarını siler (tam tarama 1440x azaltılır).
 */
export async function oturumZamanlandi(olay, env) {
  if (olay.cron !== '* * * * *') return false;
  const tarih = new Date(olay.scheduledTime);
  const dakika = tarih.getUTCMinutes();
  const gunlukTemizlik = tarih.getUTCHours() === 0 && dakika === 0;
  const oturumTemizlik = dakika % 15 === 0;
  if (!oturumTemizlik && !gunlukTemizlik) return true;
  const ifadeler = [];
  if (oturumTemizlik) {
    ifadeler.push(
      env.DB.prepare('DELETE FROM dinleme_oturumu WHERE bitis <= ?1')
        .bind(olay.scheduledTime - OTURUM_MEZAR_SURESI),
    );
  }
  if (gunlukTemizlik) {
    const gun = gunBul(tarih);
    ifadeler.push(
      env.DB.prepare(
        "DELETE FROM butce WHERE (anahtar LIKE 'yeniip:%' OR anahtar LIKE 'ipyaz:%' OR anahtar LIKE 'do_oturum:%') AND gun < ?1",
      ).bind(gun),
    );
  }
  await env.DB.batch(ifadeler);
  return true;
}
// BİRLİKTE DİNLE: bitiş
// ===================================================================================================
