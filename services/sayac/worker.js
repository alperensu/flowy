// Flowy dinlenme sayacı: bağımlılıksız modül Worker'ı.
// Bağlamalar: DB (D1, flowy-sayac), SINIR (Rate Limiting).
// Hiçbir kimlik (IP, kullanıcı aracısı, hesap) saklanmaz ya da loglanmaz.

const KANAL = /^UC[A-Za-z0-9_-]{22}$/;
const SARKI = /^[A-Za-z0-9_-]{11}$/;
const sarkiKimligi = (id) => typeof id === 'string' && id.length === 11 && SARKI.test(id);
const GOVDE_SINIRI = 1024;
const TOPLU_SINIR = 50;
const GERI_GOVDE_SINIRI = 12 * 1024;
const SURUM = /^[0-9A-Za-z.+_-]{1,20}$/;
const METIN_SINIRI = 2000;
// Günlük toplam geri bildirim üst sınırı (kötüye kullanıma karşı).
export const GUNLUK_GERI_BILDIRIM = 500;

// Sanatçı başına günlük artış sınırı (istemciden bağımsız sezgisel koruma). Sınır aşılınca
// istek yine 204 döner ama sayaç artmaz. `env.GUNLUK_SINIR` ile değiştirilebilir.
export const GUNLUK_SINIR = 2000;
export const GUNLUK_YENI_SARKI = 2000;

// Atomik UPSERT: aynı (sanatçı, ay) satırı hem aylık toplamı hem bugünkü adedi tutar.
// SQLite'ta SET sağ tarafı güncelleme öncesi değerleri okur.
export const UPSERT =
  'INSERT INTO dinleme (sanatci, ay, adet, gun, gun_adet) VALUES (?1, ?2, 1, ?3, 1) ' +
  'ON CONFLICT(sanatci, ay) DO UPDATE SET ' +
  'adet = adet + CASE WHEN gun != ?3 OR gun_adet < ?4 THEN 1 ELSE 0 END, ' +
  'gun_adet = CASE WHEN gun != ?3 THEN 1 WHEN gun_adet < ?4 THEN gun_adet + 1 ELSE gun_adet END, ' +
  'gun = ?3';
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
  'gun = ?3, ay = ?2';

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
 * Bağlama arızalıysa istek reddedilir. Bağlama yoksa yalnızca GET ve açıkça
 * yerel geliştirme için işaretlenmiş yazımlar kabul edilir.
 */
async function sinirDurumu(env, request, kova) {
  if (!env.SINIR) return request.method === 'GET' || env.YEREL_GELISTIRME === '1' ? 'tamam' : 'ariza';
  // IP yalnızca bu isteğin geçici anahtarıdır; hiçbir yere yazılmaz. Okuma ve yazma
  // ayrı kovalardadır: sayfa gezmek dinleme bildirimini düşürmez.
  const anahtar = `${kova}:${request.headers.get('CF-Connecting-IP') || 'bilinmiyor'}`;
  try {
    const { success } = await env.SINIR.limit({ key: anahtar });
    return success ? 'tamam' : 'asildi';
  } catch {
    return 'ariza';
  }
}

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
  const gunluk = Number(env.GUNLUK_SINIR) > 0 ? Number(env.GUNLUK_SINIR) : GUNLUK_SINIR;
  const ay = ayBul(simdi);
  const gun = gunBul(simdi);
  const sanatciIfade = env.DB.prepare(UPSERT).bind(id, ay, gun, gunluk);
  if (sarki === undefined) {
    await sanatciIfade.run();
  } else {
    // Yeni şarkı kotası dolduğunda bile sanatçı dinlemesi sayılır.
    const sarkiIfade = env.DB.prepare(SARKI_UPSERT).bind(sarki, ay, gun, gunluk, GUNLUK_YENI_SARKI);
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

async function discordaIlet(env, fetcher, kayit) {
  if (!env.DISCORD_WEBHOOK) return;
  const govde = {
    allowed_mentions: { parse: [] },
    embeds: [
      {
        title: 'Flowy geri bildirimi',
        description: kayit.metin ? [...kayit.metin].slice(0, 1000).join('') : '(metin yok)',
        fields: [
          { name: 'Puan', value: '★'.repeat(kayit.puan) + '☆'.repeat(5 - kayit.puan), inline: true },
          { name: 'Sürüm', value: kayit.surum, inline: true },
        ],
      },
    ],
  };
  try {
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

async function geriBildirimEkle(request, env, simdi, fetcher) {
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
  const tarih = simdi.toISOString();
  const yarin = gunBul(new Date(simdi.getTime() + 86_400_000));
  const { meta } = await env.DB.prepare(
    'INSERT INTO geri_bildirim (puan, metin, surum, tarih) SELECT ?1, ?2, ?3, ?4 ' +
      'WHERE (SELECT COUNT(*) FROM geri_bildirim WHERE tarih >= ?5 AND tarih < ?6) < ?7',
  )
    .bind(kayit.puan, kayit.metin, kayit.surum, tarih, gunBul(simdi), yarin, GUNLUK_GERI_BILDIRIM)
    .run();
  if (meta.changes === 0) {
    return yanit(429, { hata: 'Bugünlük sınıra ulaşıldı' }, { 'Retry-After': '3600' });
  }
  await discordaIlet(env, fetcher, kayit);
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

/** Kenar önbelleği (varsa): GET okumaları D1'e her seferinde gitmesin. */
async function onbellekli(request, uret) {
  const onbellek = typeof caches !== 'undefined' ? caches.default : null;
  if (onbellek) {
    try {
      const bulunan = await onbellek.match(request);
      if (bulunan) return bulunan;
    } catch {
      /* önbellek yoksa devam */
    }
  }
  const sonuc = await uret();
  if (onbellek && sonuc.status === 200) {
    try {
      await onbellek.put(request, sonuc.clone());
    } catch {
      /* yazılamazsa sorun değil */
    }
  }
  return sonuc;
}

export async function handle(request, env, simdi = new Date(), fetcher = globalThis.fetch) {
  const url = new URL(request.url);
  const { pathname } = url;
  const sanatci = /^\/v1\/sanatci\/([^/]+)$/.exec(pathname);
  const sarki = /^\/v1\/sarki\/([^/]+)$/.exec(pathname);
  let kural;
  if (pathname === '/v1/dinleme' || pathname === '/v1/geri-bildirim') kural = 'POST';
  else if (sanatci || sarki || pathname === '/v1/sarkilar') kural = 'GET';
  else return yanit(404, { hata: 'Bulunamadı' });

  if (request.method !== kural) {
    return yanit(405, { hata: 'Yöntem desteklenmiyor' }, { Allow: kural });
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
    if (geri) return await geriBildirimEkle(request, env, simdi, fetcher);
    if (kural === 'POST') return await dinlemeEkle(request, env, simdi);
    if (sarki) return await onbellekli(request, () => sarkiOku(sarki[1], env, simdi));
    if (pathname === '/v1/sarkilar') return await onbellekli(request, () => sarkilarOku(url, env, simdi));
    return await onbellekli(request, () => sanatciOku(sanatci[1], env, simdi));
  } catch {
    // Ayrıntı loglanmaz: istek bilgisi sızdırmamak için.
    return yanit(500, { hata: 'Sunucu hatası' });
  }
}

/** Haftalık cron: dinleme geçmişini ve eski şarkı kotası satırlarını budar. */
export async function temizle(env, simdi = new Date()) {
  const sinir = new Date(Date.UTC(simdi.getUTCFullYear(), simdi.getUTCMonth() - 13, 1));
  const ay = ayBul(sinir);
  await env.DB.batch([
    env.DB.prepare('DELETE FROM dinleme WHERE ay < ?1').bind(ay),
    env.DB.prepare('DELETE FROM sarki_dinleme WHERE ay < ?1').bind(ay),
    env.DB.prepare('DELETE FROM yeni_sarki_gunluk WHERE gun < ?1').bind(gunBul(simdi)),
  ]);
}

export default {
  fetch(request, env) {
    return handle(request, env);
  },
  async scheduled(_olay, env) {
    await temizle(env);
  },
};
