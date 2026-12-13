// Flowy dinlenme sayacı: bağımlılıksız modül Worker'ı.
// Bağlamalar: DB (D1, flowy-sayac), SINIR / SINIR_YAZ / SINIR_GERI (Rate Limiting: okuma, yazma, geri bildirim
// ve çökme raporu).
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
  OTURUM_SAAT_SAPMA,
  OTURUM_YAZIM_BUTCESI,
  OTURUM_YENI_IP_GUNLUK,
  OTURUM_GUNLUK_OTURUM,
  MALIYET_YENI,
  MISAFIR_SINIRI,
  MISAFIR_IP_SINIRI,
  CANLI_MESAJ_AZAMI,
  CANLI_HIZ,
  CANLI_BAGLANTI_IP_HIZ,
  EKLE_HIZ,
  KONUM_KAYIT_ARALIK,
  OTURUM_GUNLUK_ISTEK,
  OTURUM_MISAFIR_GUNLUK_ISTEK,
  MISAFIR_IP_BAGLANTI_BUTCESI, MISAFIR_IP_ONERI_BUTCESI, DO_GUNLUK_MISAFIR_BAGLANTI,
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
export const MALIYET_COKME = 4;
// Çökme/donma raporu: gövde en çok 40 KB; alanlar istemcinin kırptığı sınırlarla.
const COKME_GOVDE_SINIRI = 40 * 1024;
const COKME_ALAN = 16 * 1024;
const COKME_ILETI = 4000;
const COKME_OS = 100;
const COKME_ILK_SATIR = 200;
/** İstemcinin gönderdiği sürümlü onay beyanı; yoksa ya da farklıysa rapor kabul edilmez. */
export const COKME_ONAY = 'cokme-v1';
// Günlük toplam çökme raporu üst sınırı. `env.GUNLUK_COKME` ile değişir.
export const GUNLUK_COKME = 300;
// Discord'a saatte en çok bu kadar geri bildirim iletilir (fazlası yalnız saklanır).
const DISCORD_METIN = 1000;
// Her kova kendi bağlamasını kullanır (sınırlar bağlama başına tanımlanır).
// Çökme raporu geri bildirimle aynı (düşük) bağlamayı, ayrı bir anahtar önekiyle kullanır.
const KOVA_BAGLAMA = { oku: 'SINIR', yaz: 'SINIR_YAZ', geri: 'SINIR_GERI', cokme: 'SINIR_GERI' };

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

/** Discord embed açıklaması için üst sınır (karakter, UTF-16 uzunluğuyla). */
const DISCORD_ACIKLAMA_SINIRI = 4096;
/** Açıklamadaki toplam satır sonu sayısı; fazlası boşluğa çevrilir. */
const DISCORD_SATIR_SONU_SINIRI = 30;

/** En fazla `sinir` UTF-16 birimi alır; kod noktası bölünmez. */
function ustSinir(metin, sinir) {
  let cikti = '';
  for (const c of metin) {
    if (cikti.length + c.length > sinir) break;
    cikti += c;
  }
  return cikti;
}

/**
 * Geri bildirim metnini Discord açıklamasına çevirir. Sıra: satır sonlarını normalize et, boş
 * (boşluklu) satırları boşalt, art arda boş satırları tek boş satıra indir, toplam satır sonunu
 * sınırla, kaçır, en son kes. Böylece sonuç her zaman <= 4096 birimdir.
 */
export function geriBildirimAciklamasi(metin) {
  const ham = [...metin].slice(0, DISCORD_METIN).join('');
  const normal = ham
    .replace(/\r\n?/g, '\n')
    .replace(/^[ \t]+$/gm, '')
    .replace(/\n{3,}/g, '\n\n');
  let sayac = 0;
  const sinirli = normal.replace(/\n/g, () => (++sayac <= DISCORD_SATIR_SONU_SINIRI ? '\n' : ' '));
  return ustSinir(discordKacir(sinirli), DISCORD_ACIKLAMA_SINIRI);
}

/** Geri bildirimin Discord embed'i. */
export function geriBildirimEmbed(kayit) {
  const aciklama = geriBildirimAciklamasi(kayit.metin);
  return {
    title: 'Flowy geri bildirimi',
    description: aciklama.trim() ? aciklama : '(metin yok)',
    fields: [
      { name: 'Puan', value: '★'.repeat(kayit.puan) + '☆'.repeat(5 - kayit.puan), inline: true },
      { name: 'Sürüm', value: kayit.surum, inline: true },
    ],
  };
}

/** Discord webhook gövdesi: mention yok, `content` yok; yalnız embed. */
export function discordGovdesi(embed) {
  return { allowed_mentions: { parse: [] }, embeds: [embed] };
}

/**
 * Saatlik küresel üst sınır içinde kalıyorsa Discord'a iletir; aksi halde yalnız saklanmış kalır.
 * Geri bildirim ve çökme özetleri aynı saatlik bütçeyi (`discord:<saat>`) paylaşır.
 */
async function discordaIlet(env, simdi, fetcher, embedKur) {
  if (!env.DISCORD_WEBHOOK) return;
  try {
    const saat = simdi.toISOString().slice(0, 13);
    const { meta } = await env.DB.prepare(HARCA)
      .bind(`discord:${saat}`, 1, sayi(env.DISCORD_SAATLIK, DISCORD_SAATLIK), gunBul(simdi))
      .run();
    if (meta.changes === 0) return;
    const govde = discordGovdesi(await embedKur());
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
  const iletim = discordaIlet(env, simdi, fetcher, () => geriBildirimEmbed(kayit));
  if (ctx?.waitUntil) ctx.waitUntil(iletim);
  else await iletim;
  return yanit(204);
}

const metinMi = (d, sinir) => typeof d === 'string' && [...d].length <= sinir;

/** Çökme raporunu doğrular; geçerliyse kayıt, değilse null. */
export function cokmeDogrula(veri) {
  if (!veri || typeof veri !== 'object' || Array.isArray(veri)) return null;
  const { version, os, kind, message, backtrace = '', log_tail = '', consent } = veri;
  // Sunucu tarafı onay denetimi: kullanıcı onayını belirten sürümlü beyan zorunludur (beyan
  // gerçek tıklamayı tek başına kanıtlamaz; onaysız ya da eski istemcileri eler).
  if (consent !== COKME_ONAY) return null;
  if (typeof version !== 'string' || !SURUM.test(version)) return null;
  if (kind !== 'cokme' && kind !== 'donma') return null;
  if (!metinMi(os, COKME_OS) || !metinMi(message, COKME_ILETI)) return null;
  if (!metinMi(backtrace, COKME_ALAN) || !metinMi(log_tail, COKME_ALAN)) return null;
  const ilk = (message.split('\n').find((s) => s.trim()) ?? '').trim();
  return {
    surum: version,
    os,
    tur: kind,
    ilkSatir: [...ilk].slice(0, COKME_ILK_SATIR).join('') || '(ileti yok)',
    ileti: message,
    yigin: backtrace,
    gunluk: log_tail,
  };
}

/** Çökme özeti embed'i: sürüm, tür, iletinin ilk satırı ve bugünkü aynı rapor sayısı. */
function cokmeEmbed(kayit, sayi) {
  return {
    title: kayit.tur === 'donma' ? 'Flowy donma raporu' : 'Flowy çökme raporu',
    description: discordKacir(kayit.ilkSatir),
    fields: [
      { name: 'Sürüm', value: discordKacir(kayit.surum), inline: true },
      { name: 'Tür', value: kayit.tur, inline: true },
      { name: 'Bugün', value: String(sayi), inline: true },
    ],
  };
}

async function cokmeEkle(request, env, simdi, fetcher, ctx) {
  const bayt = await govdeOku(request, COKME_GOVDE_SINIRI);
  if (bayt === null) return yanit(413, { hata: 'Gövde çok büyük' });
  let veri;
  try {
    veri = JSON.parse(new TextDecoder('utf-8', { fatal: true }).decode(bayt));
  } catch {
    return yanit(400, { hata: 'Geçersiz JSON' });
  }
  const kayit = cokmeDogrula(veri);
  if (!kayit) return yanit(400, { hata: 'Geçersiz rapor' });
  const gun = gunBul(simdi);
  // Günlük çökme bütçesi (atomik), sonra küresel yazım bütçesi.
  const { meta: gunluk } = await env.DB.prepare(HARCA)
    .bind(`cokme:${gun}`, 1, sayi(env.GUNLUK_COKME, GUNLUK_COKME), gun)
    .run();
  if (gunluk.changes === 0) {
    return yanit(429, { hata: 'Bugünlük sınıra ulaşıldı' }, { 'Retry-After': '3600' });
  }
  if (!(await butceHarca(env, simdi, MALIYET_COKME))) return kapasite();
  await env.DB.prepare(
    'INSERT INTO cokme (surum, os, tur, ilk_satir, ileti, yigin, gunluk, tarih) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8)',
  )
    .bind(kayit.surum, kayit.os, kayit.tur, kayit.ilkSatir, kayit.ileti, kayit.yigin, kayit.gunluk, simdi.toISOString())
    .run();
  const yarin = gunBul(new Date(simdi.getTime() + 86_400_000));
  const embedKur = async () => {
    const satir = await env.DB.prepare(
      'SELECT COUNT(*) AS n FROM cokme WHERE surum = ?1 AND tur = ?2 AND ilk_satir = ?3 AND tarih >= ?4 AND tarih < ?5',
    )
      .bind(kayit.surum, kayit.tur, kayit.ilkSatir, gun, yarin)
      .first();
    return cokmeEmbed(kayit, Number(satir?.n ?? 1));
  };
  const iletim = discordaIlet(env, simdi, fetcher, embedKur);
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
  if (pathname === '/v1/dinleme' || pathname === '/v1/geri-bildirim' || pathname === '/v1/cokme') kural = 'POST';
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
  const cokme = pathname === '/v1/cokme';
  const kova = geri ? 'geri' : cokme ? 'cokme' : kural === 'POST' ? 'yaz' : 'oku';
  const sinir = await sinirDurumu(env, request, kova);
  if (sinir === 'asildi') {
    return yanit(429, { hata: 'Çok fazla istek' }, { 'Retry-After': '60' });
  }
  if (sinir === 'ariza') {
    return yanit(503, { hata: 'Geçici olarak kullanılamıyor' }, { 'Retry-After': '60' });
  }
  try {
    if (geri) return await geriBildirimEkle(request, env, simdi, fetcher, ctx);
    if (cokme) return await cokmeEkle(request, env, simdi, fetcher, ctx);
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
 * Haftalık cron: eski dinleme geçmişini, geri bildirimi, 14 günden eski çökme raporlarını ve
 * günlük kota/bütçe satırlarını budar.
 * `sarki_dinleme` budanmaz: "tüm zamanlar" toplamı kalıcıdır (büyümesi günlük yeni şarkı
 * kotasıyla sınırlıdır).
 */
export async function temizle(env, simdi = new Date()) {
  const sinir = new Date(Date.UTC(simdi.getUTCFullYear(), simdi.getUTCMonth() - 13, 1));
  const bugun = gunBul(simdi);
  const geriSiniri = new Date(simdi.getTime() - 180 * 86_400_000).toISOString();
  // En kötü durumda (günde 300 × ~36 KB) 14 gün ~150 MB: sayaçla aynı D1 veritabanının
  // sınırı içinde kalır.
  const cokmeSiniri = new Date(simdi.getTime() - 14 * 86_400_000).toISOString();
  await env.DB.batch([
    env.DB.prepare('DELETE FROM dinleme WHERE ay < ?1').bind(ayBul(sinir)),
    env.DB.prepare('DELETE FROM geri_bildirim WHERE tarih < ?1').bind(geriSiniri),
    env.DB.prepare('DELETE FROM cokme WHERE tarih < ?1').bind(cokmeSiniri),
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
// OTURUM BAŞINA ÖMÜR BÜTÇESİ: D1, en çok 100 konuk bağlantısı ayırır (IP başına 20).
// DO, öneri hızını ve ömür kotasını oturuma özgü IP özetiyle saklar. Ev sahibinin 400 istek
// bütçesi ayrıdır; dolduğunda D1 bayrağı sonraki yükseltmeleri Worker'da keser.
// UTC gün devrinde yazmaya devam etmek için ev sahibi oturumuna veya konuk bağlantısına yeni
// günlük pay ayrılır. Bu paylar küresel DO istek ve yazım giderini sınırlar.
//
//// YETKİ: Ev sahibi anahtarı oluşturma POST'unda ve WS yükseltmesinde, konuk anahtarı davet sırrında gelir. Worker,
// WebSocket yükseltmesini D1'deki sabit zamanlı özet karşılaştırmasıyla doğrular; yetkisiz ve Origin taşıyan
// istekler DO'ya hiç ulaşmaz. Rol (host|misafir), tuzlu IP özeti ve yetkili UTC günü Worker tarafından
// `X-Rol`/`X-Ip`/`X-Gun` başlığıyla verilir; istemci başlıkları DO'ya iletilmez.
//
// PROTOKOL (tek WebSocket, JSON metin çerçeveleri; taşıma bağımsız, her uç `/v1/oturum/<id>/canli`):
//   sunucu -> istemci: {"tip":"hos_geldin","rol","durum"|null,"simdi"}
//                      {"tip":"durum","sarki","konum","caliyor","zaman","simdi"}  (zaman = sunucu alım anı)
//                      {"tip":"ev","kod":"ev_kapandi"} | {"tip":"hata","kod":"biçim"}
//                      {"tip":"misafir","adet"}  (misafir katılınca/ayrılınca herkese; ev sahibine bağlanınca)
//                      {"tip":"kip","ortak"}  (misafirlere, ortak kuyruk açılınca/kapanınca; hos_geldin de "ortak" taşır)
//                      {"tip":"ekle","sarki"}  (yalnız ev sahibine: misafir önerisi, ortak kuyruk açıkken)
//                      {"tip":"hata","kod":"kapali"|"kota"|"ev_yok"}  (misafire: öneri iletilmedi)
//   ev sahibi -> sunucu: {"tip":"durum","sarki","konum","caliyor"}   (yalnız değişimde ve seyrek kalp atışında)
//                        {"tip":"kip","ortak":true|false}            (ortak kuyruk; tam iki alan)
//   misafir -> sunucu:   "ping" | {"tip":"ekle","sarki"}  (tam iki alan, yalnız ortak kuyruk açıkken, misafir başına
//                        EKLE_HIZ/dk, misafir bütçesinden); başka her çerçeve 1008 "yetkisiz" ile kapatır.
//   ping/pong: "ping" metni otomatik yanıtlanır ("pong"); DO'ya ulaşmaz.
//   Kapanış kodları: 1000 gün devri, 1009 boyut, 1008 hız/yetki, 4001 yeni ev sahibi tarafından değiştirildi, 4003 süre doldu, 4029 kota.
//
// SINIRLAR: ömür OTURUM_OMUR (6 sa, 24 sa mezar koruması); konuk üst sınırı MISAFIR_SINIRI (20, IP başına 2);
// ev sahibi mesaj hızı CANLI_HIZ (30/dk, yeniden bağlanmada korunur); IP+oturum+rol bağlantı hızı 6/dk;
// mesaj boyutu CANLI_MESAJ_AZAMI (384 UTF-8 bayt). Yeni oturum kimliği IP başına günde OTURUM_YENI_IP_GUNLUK (4);
// küresel D1 (`oturum`) ve DO (`do_oturum`) bütçeleri oluşturmayı sınırlar. IP_TUZU yoksa ve YEREL_GELISTIRME '1'
// değilse uçlar 503 döner (kapalı başarısızlık).

const OTURUM_KOVA_BAGLAMA = {
  oturumOku: 'SINIR_OTURUM_OKU', oturumYaz: 'SINIR_OTURUM_YAZ', oturumKimlik: 'SINIR_OTURUM_KIMLIK',
};
const OTURUM_ID = /^[a-f0-9]{32}$/;
const AZAMI_KONUM = 86_400_000;
const OTURUM_GOVDE = 384;
const OTURUM_BASLIK = { 'Cache-Control': 'no-store' };
const INDIR_URL = 'https://github.com/alperensu/flowy/releases/latest';

/**
 * Çalışma zamanına bağlı nesneler için dikişler. Node testlerinde WebSocketPair ve 101 yanıtı yoktur;
 * testler bu nesneyi değiştirir. Üretimde varsayılanlar kullanılır.
 */

/** Birlikte dinleme jetonu: `s2.` önekli, 1..128 bayt, yalnız `[0-9A-Za-z._-]` (uygulamadaki `join_token_valid` ile aynı). */
const KATIL_JETON = /^s2\.[A-Za-z0-9._-]{1,125}$/u;

function uygulamaAc(url) {
  const tur = url.searchParams.get('t');
  const id = url.searchParams.get('id');
  const gecerli = id && (
    (tur === 'sarki' && sarkiKimligi(id)) ||
    (tur === 'sanatci' && id.length === 24 && KANAL.test(id)) ||
    (tur === 'album' && /^MPREb_[A-Za-z0-9_-]{1,64}$/u.test(id) && !/\s/u.test(id)) ||
    (tur === 'katil' && KATIL_JETON.test(id))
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
  const satir = await env.DB.prepare('SELECT anahtar, konuk, bitis, gun, gun_yazim, misafir_baglanti FROM dinleme_oturumu WHERE id = ?1')
    .bind(id).first();
  if (!satir || satir.bitis <= simdi) return yanit(404, { hata: 'Oturum sona erdi' }, OTURUM_BASLIK);
  const karma = await ozet(yetki[1]);
  let rol = null;
  if (esitOzet(karma, satir.anahtar)) rol = 'host';
  else if (esitOzet(karma, satir.konuk)) rol = 'misafir';
  if (!rol) return yanit(403, { hata: 'Oturum okunamadı' }, OTURUM_BASLIK);
  const bugun = gunBul(new Date(simdi));
  // Bütçesi dolduğu işaretlenen oturum/rol DO'ya hiç gönderilmeden Worker'da reddedilir (oturum ömrü boyunca kalıcı).
  if (Number(satir.gun_yazim) & 1) {
    return yanit(429, { hata: 'Günlük istek sınırına ulaşıldı' }, { 'Retry-After': '3600', ...OTURUM_BASLIK });
  }
  // Rol kapsamlı kimlik hızı: konuk akını ev sahibinin yeniden bağlanmasını engelleyemez.
  const kimlik = await oturumSiniri(env, request, 'oturumKimlik', `${id}:${rol}`);
  if (kimlik !== 'tamam') return sinirYaniti(kimlik);
  // Oturum IP özeti UTC gün devrinde değişmez.
  const hamIp = request.headers.get('CF-Connecting-IP') || 'bilinmiyor';
  const ip = (await ozet(`${env.IP_TUZU ?? ''}|oturum:${id}|${hamIp}`)).slice(0, 16);
  if (!canliBaglantiHizDenetle(id, rol, ip, simdi)) {
    return yanit(429, { hata: 'Çok fazla bağlantı denemesi' }, { 'Retry-After': '60', ...OTURUM_BASLIK });
  }
  // Gece yarısı devrinden sonra ilk bağlantıda yeni UTC gününün küresel DO kotası ayrılır; bütçe bayrağı sıfırlanmaz.
  let yetkiliGun = satir.gun && satir.gun > bugun ? satir.gun : bugun;
  if (!satir.gun || satir.gun < bugun) {
    const { meta } = await env.DB.prepare(HARCA)
      .bind(gunAnahtari('do_oturum', bugun), 1, sayi(env.OTURUM_GUNLUK_OTURUM, OTURUM_GUNLUK_OTURUM), bugun)
      .run();
    if (meta.changes === 0) return kotaYaniti('do_oturum');
    const guncelle = await env.DB.prepare(
      'UPDATE dinleme_oturumu SET gun = ?2 WHERE id = ?1 AND (gun IS NULL OR gun < ?2)',
    ).bind(id, bugun).run();
    if (guncelle.meta.changes === 0) {
      await env.DB.prepare('UPDATE butce SET adet = adet - 1 WHERE anahtar = ?1')
        .bind(gunAnahtari('do_oturum', bugun)).run();
    }
    yetkiliGun = bugun;
  }
  if (!env.OTURUM) return yanit(503, { hata: 'Geçici olarak kullanılamıyor' }, OTURUM_BASLIK);
  const gunlukKonukKovasi = gunAnahtari('do_misafir', yetkiliGun);
  if (rol === 'misafir') {
    // Bağlantı sınırları yükseltme öncesi yalnız okunur; reddedilen (429/503) denemeler kota yakmaz.
    let baglanti = {};
    try {
      baglanti = JSON.parse(satir.misafir_baglanti || '{}') || {};
    } catch {
      baglanti = {};
    }
    if (Number(baglanti[ip] ?? 0) >= MISAFIR_IP_BAGLANTI_BUTCESI ||
      Number(baglanti.adet ?? 0) >= OTURUM_MISAFIR_GUNLUK_ISTEK) {
      return yanit(429, { hata: 'Oturum bağlantı sınırına ulaşıldı' }, { 'Retry-After': '3600', ...OTURUM_BASLIK });
    }
    const gunluk = await env.DB.prepare('SELECT adet FROM butce WHERE anahtar = ?1')
      .bind(gunlukKonukKovasi).first();
    if (Number(gunluk?.adet ?? 0) >= DO_GUNLUK_MISAFIR_BAGLANTI) return kotaYaniti('do_oturum');
  }
  const stub = env.OTURUM.get(env.OTURUM.idFromName(id));
  // İstemci başlıkları (Authorization dahil) iletilmez; DO yalnızca Worker'ın koyduğu bu başlıklara güvenir.
  const res = await stub.fetch(new Request('https://oturum.iç/canli', {
    headers: {
      Upgrade: 'websocket',
      'X-Rol': rol,
      'X-Bitis': String(satir.bitis),
      'X-Ip': ip,
      'X-Gun': yetkiliGun,
    },
  }));
  if (rol === 'misafir' && res.status === 101) {
    await env.DB.prepare(
      "UPDATE dinleme_oturumu SET misafir_baglanti = json_set(misafir_baglanti, ?2, " +
      "COALESCE(json_extract(misafir_baglanti, ?2), 0) + 1, '$.adet', " +
      "COALESCE(json_extract(misafir_baglanti, '$.adet'), 0) + 1) WHERE id = ?1",
    ).bind(id, '$.' + ip).run();
    await env.DB.prepare(HARCA)
      .bind(gunlukKonukKovasi, 1, DO_GUNLUK_MISAFIR_BAGLANTI, yetkiliGun).run();
  }
  if (rol === 'host' && res.status === 429 && res.headers.get('X-Butce-Bitti') === '1') {
    await env.DB.prepare(
      'UPDATE dinleme_oturumu SET gun_yazim = (gun_yazim | ?2) WHERE id = ?1',
    ).bind(id, 1).run();
    return yanit(429, { hata: 'Günlük istek sınırına ulaşıldı' }, { 'Retry-After': '3600', ...OTURUM_BASLIK });
  }
  return res;
}

/** Ortak kuyruk kip çerçevesi (yalnız ev sahibi): tam olarak {tip:"kip", ortak:boolean}. */
export function canliKipGecerli(veri) {
  return Boolean(veri) && typeof veri === 'object' && !Array.isArray(veri) &&
    Object.keys(veri).length === 2 && veri.tip === 'kip' && typeof veri.ortak === 'boolean';
}

/** Misafir öneri çerçevesi: tam olarak {tip:"ekle", sarki:<11 karakter kimlik>}. */
export function canliEkleGecerli(veri) {
  return Boolean(veri) && typeof veri === 'object' && !Array.isArray(veri) &&
    Object.keys(veri).length === 2 && veri.tip === 'ekle' && sarkiKimligi(veri.sarki);
}

/** Misafir öneri çerçevesini boyut sınırı ve biçimle birlikte okur; geçersizse null. */
function canliEkleMesajOku(mesaj) {
  let veri;
  try {
    veri = typeof mesaj === 'string' && mesaj.length <= CANLI_MESAJ_AZAMI &&
      UTF8.encode(mesaj).byteLength <= CANLI_MESAJ_AZAMI ? JSON.parse(mesaj) : null;
  } catch {
    veri = null;
  }
  return canliEkleGecerli(veri) ? veri : null;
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
    this.hostHiz = null;
    this.baglantiHiz = null;
    this.ortak = null;
    this.dusurulenler = new WeakSet();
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

  acik(ws) {
    return ws.readyState === 1 && !this.dusurulenler.has(ws) && !ws.deserializeAttachment()?.dusuruldu;
  }

  soketiIsaretle(ws, ek) {
    this.dusurulenler.add(ws);
    try {
      ws.serializeAttachment({ ...ek, dusuruldu: true });
    } catch {
      // Hata/kapanış geri çağrısında çalışma zamanı soket ekini çoktan ayırmış olabilir.
    }
  }

  soketiDusur(ws, kod, neden) {
    const ek = ws.deserializeAttachment() ?? {};
    if (this.dusurulenler.has(ws) || ek.dusuruldu) return;
    this.soketiIsaretle(ws, ek);
    this.guvenliKapat(ws, kod, neden);
    this.sinirSakla(ws, ek);
    if (ek.rol === 'misafir') this.misafirBildir();
    if (ek.rol === 'host' && !this.ctx.getWebSockets('host').some((s) => this.acik(s))) {
      this.misafirlereYayinla(JSON.stringify({ tip: 'ev', kod: 'ev_kapandi' }));
    }
  }

  guvenliGonder(ws, metin) {
    if (!this.acik(ws)) {
      if (ws.readyState === 2) this.soketiDusur(ws, 1011, 'kapalı');
      return false;
    }
    try {
      ws.send(metin);
      return true;
    } catch {
      this.soketiDusur(ws, 1011, 'gönderim hatası');
      return false;
    }
  }

  misafirSay() {
    return this.ctx.getWebSockets('misafir').filter((ws) => this.acik(ws)).length;
  }

  /** Gönderim hatası sayıyı değiştirirse son sayıyı kalan soketlere de ulaştır. */
  misafirBildir() {
    this.sayimBekliyor = true;
    if (this.sayimYapiyor) return;
    this.sayimYapiyor = true;
    try {
      while (this.sayimBekliyor) {
        this.sayimBekliyor = false;
        const metin = JSON.stringify({ tip: 'misafir', adet: this.misafirSay() });
        for (const ws of this.ctx.getWebSockets()) this.guvenliGonder(ws, metin);
      }
    } finally {
      this.sayimYapiyor = false;
    }
  }

  misafirlereYayinla(metin) {
    for (const misafir of this.ctx.getWebSockets('misafir')) this.guvenliGonder(misafir, metin);
  }

  /**
   * Ev sahibi oturum-ömrü istek sayacı UTC gece yarısında
   * sıfırlanmaz. Eşzamanlı olayların arasına bekleme girmeden dilim ayırır ve kesin sayıyı eklerde taşır.
   */
  istekHarca() {
    const soketler = this.ctx.getWebSockets().filter((ws) => this.acik(ws));
    if (!this.sayac) {
      const kayit = this.ctx.storage.kv.get('istek');
      if (kayit) {
        // Eski kayıtlarda adet kesin değerdir. Yeni kayıtlarda SQLite üst sınırı,
        // açık soketler ise o aralıkta harcanan kesin adedi taşır.
        const ust = kayit.ust ?? kayit.adet ?? 0;
        const adetler = soketler.map((ws) => ws.deserializeAttachment()?.istek)
          .filter((ek) => ek && ek.ust === ust)
          .map((ek) => ek.adet);
        this.sayac = { ust, adet: adetler.length ? Math.max(...adetler) : ust };
      } else {
        this.sayac = { ust: 0, adet: 0 };
      }
    }
    const { adet, ust } = this.sayac;
    if (adet >= OTURUM_GUNLUK_ISTEK) return false;
    if (adet === ust) {
      const yeniUst = Math.min(adet + ISTEK_KAYIT_ADIMI, OTURUM_GUNLUK_ISTEK);
      // Bir sonraki dilim kullanılmadan önce ayrılır. Soket kalmadan örnek kaybolursa
      // son dilim harcanmış sayılır; kopup bağlanmak bütçeyi geri vermez.
      this.ctx.storage.kv.put('istek', { ust: yeniUst });
      this.sayac.ust = yeniUst;
    }
    this.sayac.adet += 1;
    for (const ws of soketler) {
      ws.serializeAttachment({ ...ws.deserializeAttachment(), istek: this.sayac });
    }
    return true;
  }

  /** Bütçe dolunca hedef soketleri kapatır (etiket verilmezse tüm soketler). */
  butceKapat(kod, neden, etiket = undefined) {
    for (const soket of this.ctx.getWebSockets(etiket)) {
      this.soketiIsaretle(soket, soket.deserializeAttachment());
      this.guvenliKapat(soket, kod, neden);
    }
  }

  /** Etkin bağlantı hız kayıtlarını 60 sn penceresine ve en çok 25 girdiye sığdırır (soket eki 2 KB altında kalır). */
  baglantiTemizle(harita, simdi) {
    const etkin = [];
    for (const [k, v] of Object.entries(harita ?? {})) {
      const pencere = Array.isArray(v) ? v[0] : v?.pencere;
      const adet = Array.isArray(v) ? v[1] : v?.adet;
      if (Number.isFinite(pencere) && Number.isFinite(adet) && simdi - pencere < 60_000 && adet > 0) {
        etkin.push([k, pencere, adet]);
      }
    }
    if (etkin.length > 25) {
      etkin.sort((a, b) => ((b[2] >= 2) - (a[2] >= 2)) || (b[1] - a[1]));
      etkin.length = 25;
    }
    const sonuc = {};
    for (const [k, pencere, adet] of etkin) sonuc[k] = [pencere, adet];
    return sonuc;
  }

  baglantiBirlestir(hedef, kaynak, simdi) {
    for (const [k, v] of Object.entries(kaynak ?? {})) {
      const pencere = Array.isArray(v) ? v[0] : v?.pencere;
      const adet = Array.isArray(v) ? v[1] : v?.adet;
      if (!Number.isFinite(pencere) || !Number.isFinite(adet) || simdi - pencere >= 60_000 || adet <= 0) continue;
      const mevcut = hedef[k];
      if (!mevcut || adet > mevcut[1] || (adet === mevcut[1] && pencere > mevcut[0])) {
        hedef[k] = [pencere, adet];
      }
    }
  }

  baglantiHizOku(simdi) {
    const birlesik = {};
    if (this.baglantiHiz) this.baglantiBirlestir(birlesik, this.baglantiHiz, simdi);
    const kayit = this.ctx.storage.kv.get('sinir')?.baglanti;
    if (kayit) this.baglantiBirlestir(birlesik, kayit, simdi);
    for (const ws of this.ctx.getWebSockets()) {
      const ek = ws.deserializeAttachment();
      if (ek?.baglanti) this.baglantiBirlestir(birlesik, ek.baglanti, simdi);
    }
    this.baglantiHiz = this.baglantiTemizle(birlesik, simdi);
    return this.baglantiHiz;
  }

  /** Aynı oturumda IP+rol başına dakikalık yeniden bağlanma sınırını hibernasyonda da korur (per-fetch KV yazımı yok). */
  baglantiHizDenetle(rol, ip, simdi) {
    if (!ip) return true;
    const baglanti = this.baglantiHizOku(simdi);
    const anahtar = `${rol === 'host' ? 'h' : 'm'}:${ip}`;
    const kayit = baglanti[anahtar];
    const guncel = kayit && simdi - kayit[0] < 60_000
      ? [kayit[0], kayit[1] + 1]
      : [simdi, 1];
    baglanti[anahtar] = guncel;
    this.baglantiHiz = this.baglantiTemizle(baglanti, simdi);
    if (guncel[1] <= CANLI_BAGLANTI_IP_HIZ) {
      const acik = this.ctx.getWebSockets().find((ws) => this.acik(ws));
      if (acik) {
        acik.serializeAttachment({ ...acik.deserializeAttachment(), baglanti: this.baglantiHiz });
      }
    }
    return guncel[1] <= CANLI_BAGLANTI_IP_HIZ;
  }

  /** Ev sahibinin etkin 60 sn'lik hız penceresini yeniden bağlanmada geri yükler. */
  hostHizOku(simdi) {
    const adaylar = [];
    if (this.hostHiz) adaylar.push(this.hostHiz);
    const kayit = this.ctx.storage.kv.get('sinir')?.hiz;
    if (kayit) adaylar.push(kayit);
    for (const ws of this.ctx.getWebSockets()) {
      const ek = ws.deserializeAttachment();
      if (ek?.rol === 'host' && ek.pencere) adaylar.push({ pencere: ek.pencere, adet: ek.adet ?? 0 });
      if (ek?.hostHiz?.pencere) adaylar.push(ek.hostHiz);
    }
    let enIyi = { pencere: 0, adet: 0 };
    for (const a of adaylar) {
      if (simdi - a.pencere < 60_000 &&
        (a.adet > enIyi.adet || (a.adet === enIyi.adet && a.pencere > enIyi.pencere))) {
        enIyi = { pencere: a.pencere, adet: a.adet };
      }
    }
    this.hostHiz = enIyi;
    return enIyi;
  }

  /**
   * Etkin ev sahibi hız penceresini ve bağlantı sayaçlarını korur: başka açık soket varsa onun ekine
   * aktarır (0 SQLite yazımı); son soket kapanırken yalnız gerçekten artan veri varsa tek `'sinir'` KV yazımı yapar.
   */
  sinirSakla(ws, ek) {
    const simdi = seam.simdi();
    if (ek?.gun && gunBul(new Date(simdi)) > ek.gun) return;
    const mevcut = this.ctx.storage.kv.get('sinir') ?? {};
    const eskiHiz = mevcut.hiz && simdi - mevcut.hiz.pencere < 60_000 ? mevcut.hiz : null;
    const hizAday = [];
    if (eskiHiz) hizAday.push(eskiHiz);
    if (this.hostHiz?.pencere) hizAday.push(this.hostHiz);
    if (ek?.rol === 'host' && ek.pencere) hizAday.push({ pencere: ek.pencere, adet: ek.adet ?? 0 });
    if (ek?.hostHiz?.pencere) hizAday.push(ek.hostHiz);
    let etkinHiz = null;
    for (const a of hizAday) {
      if (simdi - a.pencere < 60_000 &&
        (a.adet > (etkinHiz?.adet ?? 0) || (etkinHiz && a.adet === etkinHiz.adet && a.pencere > etkinHiz.pencere))) {
        etkinHiz = { pencere: a.pencere, adet: a.adet };
      }
    }
    const baglanti = {};
    if (this.baglantiHiz) this.baglantiBirlestir(baglanti, this.baglantiHiz, simdi);
    if (ek?.baglanti) this.baglantiBirlestir(baglanti, ek.baglanti, simdi);
    if (mevcut.baglanti) this.baglantiBirlestir(baglanti, mevcut.baglanti, simdi);
    const kalanlar = this.ctx.getWebSockets().filter((s) => s !== ws && this.acik(s));
    for (const s of kalanlar) {
      const sek = s.deserializeAttachment();
      if (sek?.baglanti) this.baglantiBirlestir(baglanti, sek.baglanti, simdi);
      if (sek?.rol === 'host' && sek.pencere && simdi - sek.pencere < 60_000 && (sek.adet ?? 0) > (etkinHiz?.adet ?? 0)) {
        etkinHiz = { pencere: sek.pencere, adet: sek.adet };
      }
      if (sek?.hostHiz?.pencere && simdi - sek.hostHiz.pencere < 60_000 && sek.hostHiz.adet > (etkinHiz?.adet ?? 0)) {
        etkinHiz = { pencere: sek.hostHiz.pencere, adet: sek.hostHiz.adet };
      }
    }
    const temizBaglanti = this.baglantiTemizle(baglanti, simdi);
    if (etkinHiz) this.hostHiz = etkinHiz;
    this.baglantiHiz = temizBaglanti;
    if (kalanlar.length > 0) {
      const hedef = kalanlar[0];
      hedef.serializeAttachment({
        ...hedef.deserializeAttachment(),
        baglanti: temizBaglanti,
        ...(etkinHiz ? { hostHiz: etkinHiz } : {}),
      });
      return;
    }
    const hizDegisti = Boolean(etkinHiz) && (
      !eskiHiz ||
      etkinHiz.pencere !== eskiHiz.pencere ||
      (etkinHiz.adet > eskiHiz.adet && eskiHiz.adet <= CANLI_HIZ)
    );
    const eskiBaglanti = this.baglantiTemizle(mevcut.baglanti, simdi);
    let baglantiDegisti = false;
    for (const [k, [p, a]] of Object.entries(temizBaglanti)) {
      const e = eskiBaglanti[k];
      if (!e || p !== e[0] || (a > e[1] && e[1] < CANLI_BAGLANTI_IP_HIZ)) {
        baglantiDegisti = true;
        break;
      }
    }
    if (!hizDegisti && !baglantiDegisti) return;
    this.ctx.storage.kv.put('sinir', {
      ...(etkinHiz ? { hiz: etkinHiz } : eskiHiz ? { hiz: eskiHiz } : {}),
      ...(Object.keys(temizBaglanti).length > 0 ? { baglanti: temizBaglanti } : {}),
    });
  }

  /** Ortak kuyruk açık mı? Ev sahibi açar/kapatır; depolamada kalır (hibernasyonda da). */
  ortakOku() {
    if (this.ortak === null) this.ortak = this.ctx.storage.kv.get('ortak') === true;
    return this.ortak;
  }

  /** Öneri hızı ve ömür kotası aynı IP'nin soketleri arasında ve hibernasyonda korunur. */
  misafirIstekHarca(ip, simdi) {
    const sayaclar = this.ctx.storage.kv.get('misafir_istek') ?? {};
    const onceki = sayaclar[ip];
    if (onceki?.toplam >= MISAFIR_IP_ONERI_BUTCESI) return 'kota';
    const etkin = onceki && simdi - onceki.pencere < 60_000;
    const adet = etkin ? onceki.adet + 1 : 1;
    if (adet > EKLE_HIZ) return 'hız';
    sayaclar[ip] = { pencere: etkin ? onceki.pencere : simdi, adet, toplam: (onceki?.toplam ?? 0) + 1 };
    this.ctx.storage.kv.put('misafir_istek', sayaclar);
    return null;
  }

  /** Geçersiz ve ortak kuyruk kapalıyken gelen öneri denemeleri de kotaya dahildir. */
  misafirEkle(ws, ek, mesaj, simdi) {
    const sinir = this.misafirIstekHarca(ek.ip, simdi);
    if (sinir === 'kota') {
      if (!canliEkleMesajOku(mesaj)) {
        this.soketiDusur(ws, 1008, 'yetkisiz');
        return;
      }
      if (ek.kotaUyari === undefined) {
        this.guvenliGonder(ws, JSON.stringify({ tip: 'hata', kod: 'kota' }));
        if (this.acik(ws)) ws.serializeAttachment({ ...ws.deserializeAttachment(), kotaUyari: 0 });
        return;
      }
      if (ek.kotaUyari >= 3) {
        this.soketiDusur(ws, 1008, 'kota');
        return;
      }
      if (this.acik(ws)) ws.serializeAttachment({ ...ws.deserializeAttachment(), kotaUyari: ek.kotaUyari + 1 });
      return;
    }
    if (sinir === 'hız') {
      this.soketiDusur(ws, 1008, sinir);
      return;
    }
    const veri = canliEkleMesajOku(mesaj);
    if (!veri) {
      this.soketiDusur(ws, 1008, 'yetkisiz');
      return;
    }
    if (!this.ortakOku()) {
      this.guvenliGonder(ws, JSON.stringify({ tip: 'hata', kod: 'kapali' }));
      if (ek.kapaliUyari) this.soketiDusur(ws, 1008, 'kapalı');
      else if (this.acik(ws)) ws.serializeAttachment({ ...ws.deserializeAttachment(), kapaliUyari: true });
      return;
    }
    if (ek.kapaliUyari) ws.serializeAttachment({ ...ws.deserializeAttachment(), kapaliUyari: false });
    const iletilen = JSON.stringify({ tip: 'ekle', sarki: veri.sarki });
    let iletildi = false;
    for (const ev of this.ctx.getWebSockets('host')) {
      if (this.acik(ev)) iletildi = this.guvenliGonder(ev, iletilen) || iletildi;
    }
    if (!iletildi) this.guvenliGonder(ws, JSON.stringify({ tip: 'hata', kod: 'ev_yok' }));
    return true;
  }

  durumYukle() {
    if (this.yuklendi) return;
    const kayit = this.ctx.storage.kv.get('durum');
    this.durum = this.ctx.getWebSockets('host').find((ws) => this.acik(ws))
      ?.deserializeAttachment()?.durum ?? kayit ?? null;
    this.yuklendi = true;
  }

  async fetch(request) {
    const rol = request.headers.get('X-Rol');
    const bitisBaslik = request.headers.get('X-Bitis');
    const bitisIstek = bitisBaslik === null ? NaN : Number(bitisBaslik);
    const ip = request.headers.get('X-Ip') ?? '';
    const simdi = seam.simdi();
    if ((rol !== 'host' && rol !== 'misafir') || !Number.isSafeInteger(bitisIstek) ||
      bitisIstek <= 0 || bitisIstek > simdi + OTURUM_OMUR + OTURUM_SAAT_SAPMA) {
      return yanit(400, { hata: 'Geçersiz istek' }, OTURUM_BASLIK);
    }
    const bugun = gunBul(new Date(simdi));
    const sapmaGun = gunBul(new Date(simdi + OTURUM_SAAT_SAPMA));
    const gunBaslik = request.headers.get('X-Gun');
    const gun = gunBaslik ?? bugun;
    if (gunBaslik !== null && !/^\d{4}-\d{2}-\d{2}$/.test(gunBaslik)) {
      return yanit(400, { hata: 'Geçersiz istek' }, OTURUM_BASLIK);
    }
    if (gun < bugun) {
      return yanit(503, { hata: 'Gün devri' }, { 'Retry-After': '1', ...OTURUM_BASLIK });
    }
    if (gun > sapmaGun) {
      return yanit(400, { hata: 'Geçersiz istek' }, OTURUM_BASLIK);
    }
    if (rol === 'host' && !this.istekHarca()) {
      this.butceKapat(4029, 'günlük kota');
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
      for (const eski of this.ctx.getWebSockets('host')) {
        this.soketiIsaretle(eski, eski.deserializeAttachment());
        this.guvenliKapat(eski, 4001, 'yenilendi');
      }
    } else {
      const acikMisafirler = this.ctx.getWebSockets('misafir').filter((ws) => this.acik(ws));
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
      gun,
      pencere: hiz.pencere,
      adet: hiz.adet,
      ...(this.sayac ? { istek: this.sayac } : {}),
      ...(this.baglantiHiz && Object.keys(this.baglantiHiz).length > 0 ? { baglanti: this.baglantiHiz } : {}),
      ...(rol === 'host' ? { durum: this.durum } : { oneriGun: gun }),
    });
    // Ev sahibi oturum kotası yenilendi. Konuk kotası bağlantı başına ayrıldığı için eski
    // konuklar yalnız dinleyebilir; yeni günde öneri yollamak için yeniden bağlanırlar.
    for (const s of this.ctx.getWebSockets()) {
      if (s === sunucu || !this.acik(s)) continue;
      const sek = s.deserializeAttachment();
      if (sek?.rol === 'host' && sek.gun && sek.gun < gun) {
        s.serializeAttachment({ ...sek, gun });
      }
    }
    const evVar = this.ctx.getWebSockets('host').some((ws) => this.acik(ws));
    this.guvenliGonder(sunucu, JSON.stringify({
      tip: 'hos_geldin', rol, durum: evVar ? this.durum : null, simdi: seam.simdi(), ortak: this.ortakOku(),
    }));
    // Misafir katılınca herkes yeni sayıyı alır; yeni (ya da yeniden bağlanan) ev sahibi yalnız kendisi.
    if (rol === 'misafir') this.misafirBildir();
    else this.guvenliGonder(sunucu, JSON.stringify({ tip: 'misafir', adet: this.misafirSay() }));
    return seam.yukseltmeYaniti(istemci);
  }

  webSocketMessage(ws, mesaj) {
    if (!this.acik(ws)) return;
    const ek = ws.deserializeAttachment() ?? {};
    const simdi = seam.simdi();
    // Yetkili UTC günü aşıldıysa yeni günün küresel DO kotası ayrılmadan işlem/yazım yapılmaz.
    if (ek.gun && gunBul(new Date(simdi)) > ek.gun) {
      this.soketiDusur(ws, 1000, 'gün devri');
      return;
    }
    const rol = ek.rol;
    // Konuklar yalnızca öneri gönderebilir; ping çalışma zamanı tarafından yanıtlanır.
    if (rol !== 'host') {
      if (mesaj === 'ping') return;
      // Eski sunucuyla açılmış konuk soketi yeni yazım bütçesini bağlanırken alır.
      if (ek.oneriGun !== ek.gun) {
        this.soketiDusur(ws, 1000, 'yeniden bağlan');
        return;
      }
      this.misafirEkle(ws, ek, mesaj, simdi);
      return;
    }
    if (!this.istekHarca()) {
      this.butceKapat(4029, 'günlük kota');
      return;
    }
    if (typeof mesaj !== 'string' || mesaj.length > CANLI_MESAJ_AZAMI || UTF8.encode(mesaj).byteLength > CANLI_MESAJ_AZAMI) {
      this.soketiDusur(ws, 1009, 'boyut');
      return;
    }
    const guncelEk = ws.deserializeAttachment() ?? ek;
    if (simdi - guncelEk.pencere >= 60_000) {
      guncelEk.pencere = simdi;
      guncelEk.adet = 0;
    }
    guncelEk.adet += 1;
    this.hostHiz = { pencere: guncelEk.pencere, adet: guncelEk.adet };
    ws.serializeAttachment(guncelEk);
    if (guncelEk.adet > CANLI_HIZ) {
      this.soketiDusur(ws, 1008, 'hız');
      return;
    }
    let veri;
    try {
      veri = JSON.parse(mesaj);
    } catch {
      this.guvenliGonder(ws, JSON.stringify({ tip: 'hata', kod: 'biçim' }));
      return;
    }
    if (canliKipGecerli(veri)) {
      // Kip değişimi: yalnız değişince bir depolama yazımı (ev sahibi mesajı başına en çok bir yazım kalır).
      if (veri.ortak !== this.ortakOku()) {
        this.ortak = veri.ortak;
        this.ctx.storage.kv.put('ortak', veri.ortak);
        this.misafirlereYayinla(JSON.stringify({ tip: 'kip', ortak: veri.ortak }));
      }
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
    const gecerliKod = typeof code === 'number' && (code === 1000 || (code >= 3000 && code <= 4999)) ? code : 1000;
    const metin = typeof reason === 'string' ? reason : '';
    if (this.dusurulenler.has(ws) || ws.deserializeAttachment()?.dusuruldu) {
      this.guvenliKapat(ws, gecerliKod, metin);
    } else {
      this.soketiDusur(ws, gecerliKod, metin);
    }
  }

  async webSocketError(ws) {
    this.soketiDusur(ws, 1011, 'hata');
  }

  async alarm() {
    this.butceKapat(4003, 'süre doldu');
    await this.ctx.storage.deleteAll();
    this.durum = null;
    this.sayac = null;
    this.ortak = null;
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
        "DELETE FROM butce WHERE (anahtar LIKE 'yeniip:%' OR anahtar LIKE 'ipyaz:%' OR anahtar LIKE 'do_oturum:%' OR anahtar LIKE 'do_misafir:%') AND gun < ?1",
      ).bind(gun),
    );
  }
  await env.DB.batch(ifadeler);
  return true;
}
// BİRLİKTE DİNLE: bitiş
// ===================================================================================================
