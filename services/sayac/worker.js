// Flowy dinlenme sayacı: bağımlılıksız modül Worker'ı.
// Bağlamalar: DB (D1, flowy-sayac), SINIR (Rate Limiting, isteğe bağlı).
// Hiçbir kimlik (IP, kullanıcı aracısı, hesap) saklanmaz ya da loglanmaz.

const KANAL = /^UC[A-Za-z0-9_-]{22}$/;
const GOVDE_SINIRI = 1024;

export const UPSERT =
  'INSERT INTO dinleme (sanatci, ay, adet) VALUES (?1, ?2, 1) ' +
  'ON CONFLICT(sanatci, ay) DO UPDATE SET adet = adet + 1';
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

async function sinirAsildi(env, request) {
  if (!env.SINIR || typeof env.SINIR.limit !== 'function') return false;
  // IP yalnızca bu isteğin geçici anahtarıdır; hiçbir yere yazılmaz.
  const anahtar = request.headers.get('CF-Connecting-IP') || 'bilinmiyor';
  try {
    const { success } = await env.SINIR.limit({ key: anahtar });
    return !success;
  } catch {
    return false; // Sınırlayıcı arızası sayacı durdurmasın.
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
  await env.DB.prepare(UPSERT).bind(id, ayBul(simdi)).run();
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
  if (await sinirAsildi(env, request)) {
    return yanit(429, { hata: 'Çok fazla istek' }, { 'Retry-After': '60' });
  }
  try {
    return kural === 'POST'
      ? await dinlemeEkle(request, env, simdi)
      : await sanatciOku(sanatci[1], env, simdi);
  } catch {
    // Ayrıntı loglanmaz: istek bilgisi sızdırmamak için.
    return yanit(500, { hata: 'Sunucu hatası' });
  }
}

export default {
  fetch(request, env) {
    return handle(request, env);
  },
};
