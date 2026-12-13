// Flowy dinlenme sayacı: bağımlılıksız modül Worker'ı.
// Bağlamalar: DB (D1, flowy-sayac), SINIR / SINIR_YAZ / SINIR_GERI (Rate Limiting: okuma, yazma, geri bildirim
// ve çökme raporu).
// Hiçbir kimlik (IP, kullanıcı aracısı, hesap) saklanmaz ya da loglanmaz.

const KANAL = /^UC[A-Za-z0-9_-]{22}$/;
const SARKI = /^[A-Za-z0-9_-]{11}$/;
const sarkiKimligi = (id) => typeof id === 'string' && id.length === 11 && SARKI.test(id);
const GOVDE_SINIRI = 1024;
const TOPLU_SINIR = 50;
const GERI_GOVDE_SINIRI = 12 * 1024;
const SURUM = /^[0-9A-Za-z.+_-]{1,20}$/;
const METIN_SINIRI = 2000;
// Günlük toplam geri bildirim üst sınırı (kötüye kullanıma karşı). `env.GUNLUK_GERI_BILDIRIM` ile değişir.
export const GUNLUK_GERI_BILDIRIM = 500;
// D1 ücretsiz planı günde 100 bin satır yazımına izin verir; bunun altında kalan küresel bütçe.
export const GUNLUK_YAZIM_BUTCESI = 60000;
// Ücretlendirilen yazım maliyeti (satır + indeks + bütçe satırı) isteğe göre.
export const MALIYET_SANATCI = 2;
export const MALIYET_SARKI = 5;
export const MALIYET_GERI = 3;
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
export const DISCORD_SAATLIK = 20;
const DISCORD_METIN = 1000;
// Her kova kendi bağlamasını kullanır (sınırlar bağlama başına tanımlanır).
// Çökme raporu geri bildirimle aynı (düşük) bağlamayı, ayrı bir anahtar önekiyle kullanır.
const KOVA_BAGLAMA = { oku: 'SINIR', yaz: 'SINIR_YAZ', geri: 'SINIR_GERI', cokme: 'SINIR_GERI' };

const sayi = (deger, varsayilan) => (Number(deger) > 0 ? Math.floor(Number(deger)) : varsayilan);

// Sanatçı başına günlük artış sınırı (istemciden bağımsız sezgisel koruma). Sınır aşılınca
// istek yine 204 döner ama sayaç artmaz. `env.GUNLUK_SINIR` ile değiştirilebilir.
export const GUNLUK_SINIR = 2000;
export const GUNLUK_YENI_SARKI = 2000;
export const GUNLUK_YENI_SANATCI = 2000;

// Atomik UPSERT: aynı (sanatçı, ay) satırı hem aylık toplamı hem bugünkü adedi tutar.
// SQLite'ta SET sağ tarafı güncelleme öncesi değerleri okur.
// Yeni (sanatçı, ay) satırı kotası: mevcut satırlar kotayı kullanmaz, tetikleyici yeni satırı sayar.
// Günlük sınır dolunca DO UPDATE çalışmaz (satır yeniden yazılmaz).
export const UPSERT =
  'INSERT INTO dinleme (sanatci, ay, adet, gun, gun_adet) SELECT ?1, ?2, 1, ?3, 1 ' +
  'WHERE EXISTS (SELECT 1 FROM dinleme WHERE sanatci = ?1 AND ay = ?2) ' +
  'OR COALESCE((SELECT adet FROM yeni_sanatci_gunluk WHERE gun = ?3), 0) < ?5 ' +
  'ON CONFLICT(sanatci, ay) DO UPDATE SET ' +
  'adet = adet + 1, ' +
  'gun_adet = CASE WHEN gun != ?3 THEN 1 ELSE gun_adet + 1 END, ' +
  'gun = ?3 ' +
  'WHERE gun != ?3 OR gun_adet < ?4';
// Mevcut şarkılar yeni satır kotasını kullanmaz. INSERT tetikleyicisi kotayı aynı işlemde tüketir.
export const SARKI_UPSERT =
  'INSERT INTO sarki_dinleme (sarki, toplam, ay, ay_adet, gun, gun_adet) SELECT ?1, 1, ?2, 1, ?3, 1 ' +
  'WHERE EXISTS (SELECT 1 FROM sarki_dinleme WHERE sarki = ?1) ' +
  'OR COALESCE((SELECT adet FROM yeni_sarki_gunluk WHERE gun = ?3), 0) < ?5 ' +
  'ON CONFLICT(sarki) DO UPDATE SET ' +
  'toplam = toplam + CASE WHEN gun != ?3 OR gun_adet < ?4 THEN 1 ELSE 0 END, ' +
  'ay_adet = CASE WHEN ay != ?2 THEN (CASE WHEN gun != ?3 OR gun_adet < ?4 THEN 1 ELSE 0 END) ' +
  'ELSE ay_adet + (CASE WHEN gun != ?3 OR gun_adet < ?4 THEN 1 ELSE 0 END) END, ' +
  'gun_adet = CASE WHEN gun != ?3 THEN 1 WHEN gun_adet < ?4 THEN gun_adet + 1 ELSE gun_adet END, ' +
  'gun = ?3, ay = ?2 ' +
  'WHERE gun != ?3 OR gun_adet < ?4';

// Küresel atomik bütçe: tek koşullu artış, değişen satır yoksa bütçe dolmuştur.
export const HARCA =
  'INSERT INTO butce (anahtar, adet, gun) SELECT ?1, ?2, ?4 WHERE ?2 <= ?3 ' +
  'ON CONFLICT(anahtar) DO UPDATE SET adet = adet + ?2 WHERE adet + ?2 <= ?3';

export const OKU = 'SELECT adet FROM dinleme WHERE sanatci = ?1 AND ay = ?2';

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
  async scheduled(_olay, env) {
    await temizle(env);
  },
};
