// Flowy dinlenme sayacı: bağımlılıksız modül Worker'ı.
// Bağlamalar: DB (D1, flowy-sayac), SINIR / SINIR_YAZ / SINIR_GERI (Rate Limiting: okuma, yazma, geri bildirim).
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
// Discord'a saatte en çok bu kadar geri bildirim iletilir (fazlası yalnız saklanır).
export const DISCORD_SAATLIK = 20;
const DISCORD_METIN = 1000;
// Her kova kendi bağlamasını kullanır (sınırlar bağlama başına tanımlanır).
const KOVA_BAGLAMA = {
  oku: 'SINIR', yaz: 'SINIR_YAZ', geri: 'SINIR_GERI',
  oturumOku: 'SINIR_OTURUM_OKU', oturumYaz: 'SINIR_OTURUM_YAZ',
};
const OTURUM_ID = /^[a-f0-9]{32}$/;
const OTURUM_TTL = 120_000;
const OTURUM_GOVDE = 384;
const OTURUM_YAZIM_BUTCESI = 30000;
const AZAMI_KONUM = 86_400_000;
const OTURUM_BASLIK = { 'Cache-Control': 'no-store' };
const INDIR_URL = 'https://github.com/alperensu/flowy/releases/latest';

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
<p id="indir" hidden>Flowy yüklü değilse <a href="${INDIR_URL}">Flowy'yi indir</a>.</p>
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

async function oturumOku(id, env, simdi) {
  const satir = await env.DB.prepare(
    'SELECT sarki AS track, konum AS position, caliyor AS playing, zaman AS timestamp ' +
    'FROM dinleme_oturumu WHERE id = ?1 AND bitis > ?2 AND sarki IS NOT NULL',
  ).bind(id, simdi).first();
  if (!satir) return yanit(404, { hata: 'Oturum sona erdi' }, OTURUM_BASLIK);
  return yanit(200, { ...satir, playing: Boolean(satir.playing), now: simdi }, OTURUM_BASLIK);
}

async function oturumYaz(request, id, env, simdi) {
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
  const bitir = veri?.end === true && Object.keys(veri).length === 1;
  if (!bitir && (!sarkiKimligi(veri?.track) || !Number.isSafeInteger(veri.position) ||
    veri.position < 0 || veri.position > AZAMI_KONUM || typeof veri.playing !== 'boolean' ||
    !Number.isSafeInteger(veri.timestamp) || veri.timestamp <= 0 || Object.keys(veri).length !== 4)) {
    return yanit(400, { hata: 'Geçersiz oturum durumu' }, OTURUM_BASLIK);
  }
  // Sunucu saati konumu ilk alındığı ana sabitler. Konuk saatiyle fark GET'teki now ile giderilir.
  // Kalıcı oturum anahtarı olarak yalnızca özeti saklanır.
  const ozet = await crypto.subtle.digest('SHA-256', new TextEncoder().encode(yetki[1]));
  const anahtar = Array.from(new Uint8Array(ozet), (b) => b.toString(16).padStart(2, '0')).join('');
  if (!bitir && !(await butceHarca(env, new Date(simdi), 5, 'oturum',
    sayi(env.OTURUM_YAZIM_BUTCESI, OTURUM_YAZIM_BUTCESI)))) return kapasite();
  const ifade = bitir
    ? env.DB.prepare(
      'UPDATE dinleme_oturumu SET sarki = NULL, konum = 0, caliyor = 0 ' +
      'WHERE id = ?1 AND anahtar = ?2 AND bitis > ?3',
    ).bind(id, anahtar, simdi)
    : env.DB.prepare(
      'INSERT INTO dinleme_oturumu (id, anahtar, sarki, konum, caliyor, zaman, bitis) ' +
      'VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7) ON CONFLICT(id) DO UPDATE SET ' +
      'sarki = excluded.sarki, konum = excluded.konum, caliyor = excluded.caliyor, ' +
      'zaman = excluded.zaman, bitis = excluded.bitis ' +
      'WHERE anahtar = excluded.anahtar AND sarki IS NOT NULL AND bitis > excluded.zaman',
    ).bind(id, anahtar, veri.track, veri.position, Number(veri.playing), simdi, simdi + OTURUM_TTL);
  const { meta } = await ifade.run();
  return meta.changes > 0 ? yanit(204, null, OTURUM_BASLIK)
    : yanit(403, { hata: 'Oturum yazılamadı' }, OTURUM_BASLIK);
}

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
async function butceHarca(env, simdi, maliyet, kova = 'yazim',
  limit = sayi(env.GUNLUK_YAZIM_BUTCESI, GUNLUK_YAZIM_BUTCESI)) {
  const gun = gunBul(simdi);
  const { meta } = await env.DB.prepare(HARCA)
    .bind(`${kova}:${gun}`, maliyet, limit, gun)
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
  if (pathname === '/ac') {
    return request.method === 'GET' ? uygulamaAc(url)
      : yanit(405, { hata: 'Yöntem desteklenmiyor' }, { Allow: 'GET' });
  }
  const oturum = /^\/v1\/oturum\/([^/]+)$/.exec(pathname);
  const sanatci = /^\/v1\/sanatci\/([^/]+)$/.exec(pathname);
  const sarki = /^\/v1\/sarki\/([^/]+)$/.exec(pathname);
  let kural;
  if (pathname === '/v1/dinleme' || pathname === '/v1/geri-bildirim') kural = 'POST';
  else if (oturum) {
    if (!OTURUM_ID.test(oturum[1])) return yanit(400, { hata: 'Geçersiz oturum kimliği' }, OTURUM_BASLIK);
    kural = request.method === 'POST' ? 'POST' : 'GET';
  }
  else if (sanatci || sarki || pathname === '/v1/sarkilar') kural = 'GET';
  else return yanit(404, { hata: 'Bulunamadı' });

  if (request.method !== kural) {
    return yanit(405, { hata: 'Yöntem desteklenmiyor' }, { Allow: oturum ? 'GET, POST' : kural });
  }
  const jsonMu = (request.headers.get('Content-Type') ?? '').split(';')[0].trim().toLowerCase() === 'application/json';
  if (kural === 'POST' && !jsonMu) {
    return yanit(415, { hata: 'Content-Type application/json olmalı' });
  }
  const geri = pathname === '/v1/geri-bildirim';
  const kova = oturum ? (kural === 'POST' ? 'oturumYaz' : 'oturumOku')
    : geri ? 'geri' : kural === 'POST' ? 'yaz' : 'oku';
  const sinir = await sinirDurumu(env, request, kova);
  if (sinir === 'asildi') {
    return yanit(429, { hata: 'Çok fazla istek' }, { 'Retry-After': '60' });
  }
  if (sinir === 'ariza') {
    return yanit(503, { hata: 'Geçici olarak kullanılamıyor' }, { 'Retry-After': '60' });
  }
  try {
    if (oturum) return await (kural === 'POST'
      ? oturumYaz(request, oturum[1], env, simdi.getTime())
      : oturumOku(oturum[1], env, simdi.getTime()));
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
    if (olay.cron === '* * * * *') {
      await env.DB.prepare('DELETE FROM dinleme_oturumu WHERE bitis <= ?1').bind(olay.scheduledTime).run();
    } else {
      await temizle(env);
    }
  },
};
