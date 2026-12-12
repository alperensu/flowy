// Flowy dinlenme sayacı: bağımlılıksız modül Worker'ı.
// Bağlamalar: DB (D1, flowy-sayac), SINIR (Rate Limiting, isteğe bağlı).
// Hiçbir kimlik (IP, kullanıcı aracısı, hesap) saklanmaz ya da loglanmaz.

const KANAL = /^UC[A-Za-z0-9_-]{22}$/;
const GOVDE_SINIRI = 1024;

// Sanatçı başına günlük artış sınırı (istemciden bağımsız sezgisel koruma). Sınır aşılınca
// istek yine 204 döner ama sayaç artmaz. `env.GUNLUK_SINIR` ile değiştirilebilir.
export const GUNLUK_SINIR = 2000;

// Atomik UPSERT: aynı (sanatçı, ay) satırı hem aylık toplamı hem bugünkü adedi tutar.
// SQLite'ta SET sağ tarafı güncelleme öncesi değerleri okur.
export const UPSERT =
  'INSERT INTO dinleme (sanatci, ay, adet, gun, gun_adet) VALUES (?1, ?2, 1, ?3, 1) ' +
  'ON CONFLICT(sanatci, ay) DO UPDATE SET ' +
  'adet = adet + CASE WHEN gun != ?3 OR gun_adet < ?4 THEN 1 ELSE 0 END, ' +
  'gun_adet = CASE WHEN gun != ?3 THEN 1 WHEN gun_adet < ?4 THEN gun_adet + 1 ELSE gun_adet END, ' +
  'gun = ?3';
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
 * Hız sınırı sonucu: 'tamam' | 'asildi' | 'ariza'. Bağlama tanımlıysa ve hata verirse
 * istek reddedilir (kapalı davranış). Bağlama hiç yoksa sınır uygulanmaz; dağıtımda
 * SINIR zorunludur (README).
 */
async function sinirDurumu(env, request, kova) {
  if (!env.SINIR) return 'tamam';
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
  const gunluk = Number(env.GUNLUK_SINIR) > 0 ? Number(env.GUNLUK_SINIR) : GUNLUK_SINIR;
  await env.DB.prepare(UPSERT).bind(id, ayBul(simdi), gunBul(simdi), gunluk).run();
  return yanit(204);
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

export async function handle(request, env, simdi = new Date()) {
  const { pathname } = new URL(request.url);
  const sanatci = /^\/v1\/sanatci\/([^/]+)$/.exec(pathname);
  let kural;
  if (pathname === '/v1/dinleme') kural = 'POST';
  else if (sanatci) kural = 'GET';
  else return yanit(404, { hata: 'Bulunamadı' });

  if (request.method !== kural) {
    return yanit(405, { hata: 'Yöntem desteklenmiyor' }, { Allow: kural });
  }
  const sinir = await sinirDurumu(env, request, kural === 'POST' ? 'yaz' : 'oku');
  if (sinir === 'asildi') {
    return yanit(429, { hata: 'Çok fazla istek' }, { 'Retry-After': '60' });
  }
  if (sinir === 'ariza') {
    return yanit(503, { hata: 'Geçici olarak kullanılamıyor' }, { 'Retry-After': '60' });
  }
  try {
    if (kural === 'POST') return await dinlemeEkle(request, env, simdi);
    return await onbellekli(request, () => sanatciOku(sanatci[1], env, simdi));
  } catch {
    // Ayrıntı loglanmaz: istek bilgisi sızdırmamak için.
    return yanit(500, { hata: 'Sunucu hatası' });
  }
}

/** Haftalık cron: 13 aydan eski satırları siler (tablo sınırsız büyümesin). */
export async function temizle(env, simdi = new Date()) {
  const sinir = new Date(Date.UTC(simdi.getUTCFullYear(), simdi.getUTCMonth() - 13, 1));
  await env.DB.prepare('DELETE FROM dinleme WHERE ay < ?1').bind(ayBul(sinir)).run();
}

export default {
  fetch(request, env) {
    return handle(request, env);
  },
  async scheduled(_olay, env) {
    await temizle(env);
  },
};
