import assert from 'node:assert/strict';
import { readFileSync, readdirSync } from 'node:fs';
import { DatabaseSync } from 'node:sqlite';
import { test } from 'node:test';
import worker, {
  GUNLUK_GERI_BILDIRIM, GUNLUK_YENI_SARKI, MALIYET_OKUMA, MALIYET_YAYIN, MALIYET_YENI, OTURUM_OMUR, OTURUM_YENI_IP_GUNLUK,
  UPSERT as UPSERT_SQL, ayBul, discordKacir, geriBildirimDogrula, handle, temizle,
} from './worker.js';

const ID = 'UCabcdefghijklmnopqrstuv';
const URL_BASE = 'https://sayac.test';

// Wrangler gibi her migration dosyasını bir işlemde ve bir kez uygula.
function semayiYukselt(db) {
  db.exec('CREATE TABLE IF NOT EXISTS d1_migrations (name TEXT PRIMARY KEY)');
  for (const ad of readdirSync(new URL('./migrations/', import.meta.url)).sort()) {
    if (db.prepare('SELECT 1 FROM d1_migrations WHERE name = ?').get(ad)) continue;
    db.exec('BEGIN');
    try {
      db.exec(readFileSync(new URL(`./migrations/${ad}`, import.meta.url), 'utf8'));
      db.prepare('INSERT INTO d1_migrations (name) VALUES (?)').run(ad);
      db.exec('COMMIT');
    } catch (e) {
      db.exec('ROLLBACK');
      throw e;
    }
  }
}

// Gerçek SQLite üzerinde Worker'ın SQL ifadelerini sınayan bellek içi D1 taklidi.
function sahteDb(db = new DatabaseSync(':memory:')) {
  semayiYukselt(db);
  return {
    sqlite: db,
    async batch(ifadeler) {
      db.exec('BEGIN');
      try {
        for (const i of ifadeler) db.prepare(i.sql).run(...i.args);
        db.exec('COMMIT');
      } catch (e) {
        db.exec('ROLLBACK');
        throw e;
      }
      return ifadeler.map(() => ({ success: true }));
    },
    prepare(sql) {
      return {
        bind(...args) {
          return {
            async run() {
              const { changes } = db.prepare(sql).run(...args);
              return { success: true, meta: { changes } };
            },
            async first() {
              return db.prepare(sql).get(...args) ?? null;
            },
            async all() {
              return { results: db.prepare(sql).all(...args) };
            },
            sql,
            args,
          };
        },
      };
    },
  };
}

const yerelEnv = (DB = sahteDb()) => ({ DB, YEREL_GELISTIRME: '1' });

const adet = (db, id, ay) =>
  db.sqlite.prepare('SELECT adet FROM dinleme WHERE sanatci = ? AND ay = ?').get(id, ay)?.adet;
const satirSayisi = (db) => db.sqlite.prepare('SELECT COUNT(*) AS n FROM dinleme').get().n;

const ARALIK = new Date('2026-12-31T23:59:59Z');
const OCAK = new Date('2027-01-01T00:00:00Z');

const JSON_BASLIK = { 'Content-Type': 'application/json' };

test('uygulama bağlantısı üç hedefi açar, CSP nonce ve indirme yedeği içerir', async () => {
  for (const [tur, id] of [['sarki', 'dQw4w9WgXcQ'], ['sanatci', ID], ['album', 'MPREb_a-b_12']]) {
    const r = await handle(new Request(URL_BASE + '/ac?t=' + tur + '&id=' + id), {});
    assert.equal(r.status, 200);
    assert.equal(r.headers.get('Content-Type'), 'text/html; charset=utf-8');
    assert.equal(r.headers.get('Referrer-Policy'), 'no-referrer');
    const csp = r.headers.get('Content-Security-Policy');
    const nonce = /script-src 'nonce-([a-f0-9]{32})'/.exec(csp)[1];
    const html = await r.text();
    assert.ok(csp.startsWith("default-src 'none';"));
    assert.ok(!csp.includes('unsafe-inline'));
    assert.ok(html.includes('<script nonce="' + nonce + '">'));
    assert.ok(html.includes('location.href = "flowy://' + tur + '/' + id + '"'));
    assert.ok(html.includes('1500'));
    assert.ok(html.includes("Flowy'yi indir"));
    assert.ok(html.includes('https://github.com/alperensu/flowy/releases/latest'));
  }
  for (const query of [
    't=album&id=MPREb_x%0A', 't=sarki&id=dQw4w9WgXcQ%22',
    't=sarki&t=sanatci&id=dQw4w9WgXcQ', 't=sanatci&id=dQw4w9WgXcQ',
    't=https&id=dQw4w9WgXcQ',
  ]) {
    const r = await handle(new Request(URL_BASE + '/ac?' + query), {});
    assert.equal(r.status, 400);
  }
  assert.equal((await handle(new Request(URL_BASE + '/ac', { method: 'POST' }), {})).status, 405);
});

const OTURUM = 'a'.repeat(32);
const OTURUM_ANAHTAR = 'c'.repeat(32);
const OTURUM_DURUM = { track: 'dQw4w9WgXcQ', position: 4200, playing: true, timestamp: ARALIK.getTime() };
const KONUK = 'e'.repeat(32);
// Oturum oluşturan istek konuk anahtarını taşır (yalnız ilk yazımda saklanır; sonraki yayınlarda yok sayılır).
const konukli = (body) => (body && typeof body === 'object' && !('end' in body) && !('konuk' in body) ? { konuk: KONUK, ...body } : body);
const oturumIstek = (id = OTURUM, body, token = OTURUM_ANAHTAR) => new Request(
  URL_BASE + '/v1/oturum/' + id, body === undefined ? {} : {
    method: 'POST',
    body: typeof body === 'string' ? body : JSON.stringify(konukli(body)),
    headers: { ...JSON_BASLIK, ...(token ? { Authorization: 'Bearer ' + token } : {}) },
  },
);

test('oturumun yazma anahtarı saklanmaz, konuk durumu okuyabilir ve yalnız ev sahibi değiştirebilir', async () => {
  const env = yerelEnv();
  const later = new Date(ARALIK.getTime() + 5000);
  assert.equal((await handle(oturumIstek(), env, ARALIK)).status, 404);
  assert.equal((await handle(oturumIstek(OTURUM, OTURUM_DURUM, ''), env, ARALIK)).status, 401);
  assert.equal((await handle(oturumIstek(OTURUM, OTURUM_DURUM), env, ARALIK)).status, 204);
  assert.notEqual(env.DB.sqlite.prepare('SELECT anahtar FROM dinleme_oturumu').get().anahtar, OTURUM_ANAHTAR);
  const durdu = { ...OTURUM_DURUM, position: 5100, playing: false };
  assert.equal((await handle(oturumIstek(OTURUM, durdu, 'd'.repeat(32)), env, later)).status, 403);
  const r = await handle(oturumIstek(), env, later);
  assert.equal(r.headers.get('Cache-Control'), 'no-store');
  assert.deepEqual(await r.json(), { ...OTURUM_DURUM, now: later.getTime() });
  assert.equal((await handle(oturumIstek(OTURUM, durdu), env, later)).status, 204);
  assert.equal((await (await handle(oturumIstek(), env, later)).json()).playing, false);
  assert.equal((await handle(oturumIstek(OTURUM, { end: true }), env, later)).status, 204);
  assert.equal((await handle(oturumIstek(), env, later)).status, 404);
  assert.equal((await handle(oturumIstek(OTURUM, OTURUM_DURUM), env, later)).status, 403);
});

test('oturum TTL sınırında okunmaz ve dakika cron işi veriyi siler', async () => {
  const env = yerelEnv();
  assert.equal((await handle(oturumIstek(OTURUM, OTURUM_DURUM), env, ARALIK)).status, 204);
  const expiry = ARALIK.getTime() + 120_000;
  assert.equal((await handle(oturumIstek(), env, new Date(expiry - 1))).status, 200);
  assert.equal((await handle(oturumIstek(), env, new Date(expiry))).status, 404);
  await worker.scheduled({ cron: '* * * * *', scheduledTime: expiry }, env);
  assert.equal(env.DB.sqlite.prepare('SELECT count(*) AS n FROM dinleme_oturumu').get().n, 0);
});

const konukIstek = (id = OTURUM) => new Request(URL_BASE + '/v1/oturum/' + id, { headers: { Authorization: 'Bearer ' + KONUK } });
const OTURUM_BUTCE = 'oturum:2026-12-31';
const ozetIstek = (id, body, token, ip) => {
  const r = oturumIstek(id, body, token);
  if (ip) r.headers.set('CF-Connecting-IP', ip);
  return r;
};

test('yetki bütçeden önce denetlenir: anahtarsız ve yanlış anahtarlı istek bütçe harcamaz', async () => {
  const env = yerelEnv();
  assert.equal((await handle(oturumIstek(OTURUM, OTURUM_DURUM), env, ARALIK)).status, 204);
  const once = butceSatiri(env.DB, OTURUM_BUTCE);
  assert.equal(once, MALIYET_YENI);
  // Yetkisiz (Authorization yok): D1'e hiç dokunmaz.
  assert.equal((await handle(oturumIstek(OTURUM, OTURUM_DURUM, ''), env, ARALIK)).status, 401);
  // Var olan oturuma yanlış anahtar: 403 ve bütçe satırı değişmez.
  for (let i = 0; i < 25; i++) {
    assert.equal((await handle(oturumIstek(OTURUM, OTURUM_DURUM, 'd'.repeat(32)), env, ARALIK)).status, 403);
  }
  assert.equal(butceSatiri(env.DB, OTURUM_BUTCE), once);
  // Bitirme de yanlış anahtarla bütçe harcamaz.
  assert.equal((await handle(oturumIstek(OTURUM, { end: true }, 'd'.repeat(32)), env, ARALIK)).status, 403);
  assert.equal(butceSatiri(env.DB, OTURUM_BUTCE), once);
  // Yetkili güncelleme bütçeden düşer.
  assert.equal((await handle(oturumIstek(OTURUM, OTURUM_DURUM), env, ARALIK)).status, 204);
  assert.equal(butceSatiri(env.DB, OTURUM_BUTCE), once + MALIYET_YAYIN);
  // Geçersiz gövde de bütçe harcamaz.
  assert.equal((await handle(oturumIstek(OTURUM, { ...OTURUM_DURUM, position: -1 }), env, ARALIK)).status, 400);
  assert.equal(butceSatiri(env.DB, OTURUM_BUTCE), once + MALIYET_YAYIN);
});

test('bütçe dolunca yetkili yayın 503 alır; yanlış anahtar yine 403, okuma sürer', async () => {
  const env = { ...yerelEnv(), OTURUM_YAZIM_BUTCESI: String(MALIYET_YENI + MALIYET_YAYIN) };
  assert.equal((await handle(oturumIstek(OTURUM, OTURUM_DURUM), env, ARALIK)).status, 204);
  assert.equal((await handle(oturumIstek(OTURUM, OTURUM_DURUM), env, ARALIK)).status, 204);
  const dolu = await handle(oturumIstek(OTURUM, OTURUM_DURUM), env, ARALIK);
  assert.equal(dolu.status, 503);
  assert.equal(dolu.headers.get('Retry-After'), '3600');
  assert.equal((await handle(oturumIstek(OTURUM, OTURUM_DURUM, 'd'.repeat(32)), env, ARALIK)).status, 403);
  assert.equal((await handle(oturumIstek(), env, ARALIK)).status, 200);
  // Yeni gün bütçeyi yeniler.
  assert.equal((await handle(oturumIstek(OTURUM, OTURUM_DURUM), env, OCAK)).status, 204);
});

test('yeni oturum kimliği IP başına günde sınırlıdır; sınır yetkili güncellemeleri etkilemez', async () => {
  const env = { ...yerelEnv(), IP_TUZU: 'tuz' };
  const kimlik = (n) => n.toString(16).padStart(32, '0');
  for (let n = 1; n <= OTURUM_YENI_IP_GUNLUK; n++) {
    assert.equal((await handle(ozetIstek(kimlik(n), OTURUM_DURUM, OTURUM_ANAHTAR, '1.1.1.1'), env, ARALIK)).status, 204, `oturum ${n}`);
  }
  const fazla = await handle(ozetIstek(kimlik(99), OTURUM_DURUM, OTURUM_ANAHTAR, '1.1.1.1'), env, ARALIK);
  assert.equal(fazla.status, 429);
  assert.equal(fazla.headers.get('Retry-After'), '3600');
  assert.equal(env.DB.sqlite.prepare('SELECT COUNT(*) AS n FROM dinleme_oturumu WHERE id = ?').get(kimlik(99)).n, 0);
  // Var olan oturum aynı IP'den yazmaya devam eder; başka IP yeni oturum açabilir.
  assert.equal((await handle(ozetIstek(kimlik(1), OTURUM_DURUM, OTURUM_ANAHTAR, '1.1.1.1'), env, ARALIK)).status, 204);
  assert.equal((await handle(ozetIstek(kimlik(99), OTURUM_DURUM, OTURUM_ANAHTAR, '2.2.2.2'), env, ARALIK)).status, 204);
  // IP düz metin olarak saklanmaz; sayaç anahtarı tuzlu özetin kısaltmasıdır ve ertesi gün cron ile silinir.
  const anahtarlar = env.DB.sqlite.prepare("SELECT anahtar FROM butce WHERE anahtar LIKE 'yeniip:%'").all().map((r) => r.anahtar);
  assert.equal(anahtarlar.length, 2);
  for (const a of anahtarlar) {
    assert.match(a, /^yeniip:[0-9a-f]{16}:2026-12-31$/);
    assert.ok(!a.includes('1.1.1.1') && !a.includes('2.2.2.2'));
  }
  assert.equal(await (async () => {
    await worker.scheduled({ cron: '* * * * *', scheduledTime: OCAK.getTime() }, env);
    return env.DB.sqlite.prepare("SELECT COUNT(*) AS n FROM butce WHERE anahtar LIKE 'yeniip:%'").get().n;
  })(), 0);
  assert.equal(butceSatiri(env.DB, OTURUM_BUTCE) > 0, true);
});

test('oturum başına hız sınırı yalnız yetkili isteklere uygulanır (kimlik herkese açık)', async () => {
  const sayilan = [];
  const env = {
    ...yerelEnv(),
    SINIR_OTURUM_YAZ: { limit: async () => ({ success: true }) },
    SINIR_OTURUM_OKU: { limit: async () => ({ success: true }) },
    SINIR_OTURUM_KIMLIK: { limit: async ({ key }) => (sayilan.push(key), { success: sayilan.length <= 2 }) },
  };
  assert.equal((await handle(oturumIstek(OTURUM, OTURUM_DURUM), env, ARALIK)).status, 204);
  // Yanlış anahtarla bombardıman oturum sayacını doldurmaz: ev sahibi 429'a düşürülemez.
  for (let i = 0; i < 10; i++) await handle(oturumIstek(OTURUM, OTURUM_DURUM, 'd'.repeat(32)), env, ARALIK);
  assert.equal(sayilan.length, 1);
  assert.equal((await handle(oturumIstek(OTURUM, OTURUM_DURUM), env, ARALIK)).status, 204);
  const sinirli = await handle(oturumIstek(OTURUM, OTURUM_DURUM), env, ARALIK);
  assert.equal(sinirli.status, 429);
  assert.deepEqual(sayilan, [`oturumKimlik:${OTURUM}`, `oturumKimlik:${OTURUM}`, `oturumKimlik:${OTURUM}`]);
  // Sınır bağlaması yoksa (yerel olmayan ortam) kapalı kalır.
  const kapali = { DB: env.DB, SINIR_OTURUM_YAZ: env.SINIR_OTURUM_YAZ };
  assert.equal((await handle(oturumIstek(OTURUM, OTURUM_DURUM), kapali, ARALIK)).status, 503);
});

test('dinleyen işareti: konuk okuyunca ev sahibi bunu öğrenir; okuma işareti seyrek yazılır', async () => {
  const env = yerelEnv();
  const T0 = new Date('2026-12-31T12:00:00Z'); // gün sınırına uzak
  const ilk = await handle(oturumIstek(OTURUM, OTURUM_DURUM), env, T0);
  assert.equal(ilk.status, 204);
  assert.equal(ilk.headers.get('X-Dinleyen'), '0');
  const yoklama = (t) => handle(new Request(URL_BASE + '/v1/oturum/' + OTURUM + '/dinleyen'), env, new Date(T0.getTime() + t));
  assert.deepEqual(await (await yoklama(1000)).json(), { dinleyen: false });
  const butce0 = butceSatiri(env.DB, OTURUM_BUTCE);
  // Konuk okur: işaret yazılır (bütçeden MALIYET_OKUMA düşer), yoklama true döner.
  assert.equal((await handle(konukIstek(), env, new Date(T0.getTime() + 2000))).status, 200);
  assert.equal(butceSatiri(env.DB, OTURUM_BUTCE), butce0 + MALIYET_OKUMA);
  assert.deepEqual(await (await yoklama(3000)).json(), { dinleyen: true });
  // 10 sn içinde tekrar okumalar yazma ve bütçe harcamaz (2 sn'de bir okuyan konuk).
  for (const t of [4000, 6000, 8000, 10_000]) await handle(konukIstek(), env, new Date(T0.getTime() + t));
  assert.equal(butceSatiri(env.DB, OTURUM_BUTCE), butce0 + MALIYET_OKUMA);
  // Yoklama bütçe harcamaz.
  await yoklama(5000);
  assert.equal(butceSatiri(env.DB, OTURUM_BUTCE), butce0 + MALIYET_OKUMA);
  // Ev sahibinin sonraki yayını dinleyeni bildirir (X-Dinleyen: 1); konuk kesilince 30 sn sonra söner.
  const yayin = await handle(oturumIstek(OTURUM, OTURUM_DURUM), env, new Date(T0.getTime() + 11_000));
  assert.equal(yayin.headers.get('X-Dinleyen'), '1');
  const sonra = await handle(oturumIstek(OTURUM, OTURUM_DURUM), env, new Date(T0.getTime() + 60_000));
  assert.equal(sonra.headers.get('X-Dinleyen'), '0');
  assert.deepEqual(await (await yoklama(61_000)).json(), { dinleyen: false });
  assert.equal((await handle(new Request(URL_BASE + '/v1/oturum/' + 'e'.repeat(32) + '/dinleyen'), env, T0)).status, 404);
  assert.equal((await handle(new Request(URL_BASE + '/v1/oturum/' + OTURUM + '/dinleyen', { method: 'POST' }), env, T0)).status, 405);
});

test('oturum bağlamaları ve bütçe değişkenleri wrangler.jsonc ile tutarlı', () => {
  const cfg = wranglerOku();
  const sinirlar = Object.fromEntries(cfg.ratelimits.map((r) => [r.name, [r.namespace_id, r.simple.limit, r.simple.period]]));
  assert.deepEqual(sinirlar.SINIR_OTURUM_OKU, ['1004', 90, 60]);
  assert.deepEqual(sinirlar.SINIR_OTURUM_YAZ, ['1005', 30, 60]);
  assert.deepEqual(sinirlar.SINIR_OTURUM_KIMLIK, ['1006', 12, 60]);
  const kimlikler = cfg.ratelimits.map((r) => r.namespace_id);
  assert.equal(new Set(kimlikler).size, kimlikler.length, 'namespace_id benzersiz');
  assert.equal(cfg.vars.OTURUM_YAZIM_BUTCESI, '30000');
  assert.equal(cfg.vars.OTURUM_YENI_IP_GUNLUK, String(OTURUM_YENI_IP_GUNLUK));
  // Oturum bütçesi + sayaç bütçesi D1 ücretsiz planının günlük 100 bin satır yazımını aşmaz.
  assert.ok(Number(cfg.vars.OTURUM_YAZIM_BUTCESI) + Number(cfg.vars.GUNLUK_YAZIM_BUTCESI) <= 100_000);
});

test('oturum gövde, tür, konum ve hız sınırlarını uygular', async () => {
  const env = yerelEnv();
  assert.equal((await handle(oturumIstek('XYZ'), env, ARALIK)).status, 400);
  assert.equal((await handle(oturumIstek(OTURUM, ' '.repeat(385)), env, ARALIK)).status, 413);
  for (const payload of [
    { ...OTURUM_DURUM, track: '../x' }, { ...OTURUM_DURUM, position: -1 },
    { ...OTURUM_DURUM, position: 86_400_001 }, { ...OTURUM_DURUM, timestamp: '1' },
    { ...OTURUM_DURUM, playing: 1 }, { ...OTURUM_DURUM, ad: 'Deniz' }, null,
  ]) {
    assert.equal((await handle(oturumIstek(OTURUM, payload), env, ARALIK)).status, 400);
  }
  assert.equal((await handle(oturumIstek(OTURUM, OTURUM_DURUM), {
    ...env, SINIR_OTURUM_YAZ: { limit: async () => ({ success: false }) },
  }, ARALIK)).status, 429);
  assert.equal((await handle(oturumIstek(), {
    ...env, SINIR_OTURUM_OKU: { limit: async () => ({ success: false }) },
  }, ARALIK)).status, 429);
});

const post = (govde, ek = {}) =>
  new Request(`${URL_BASE}/v1/dinleme`, {
    method: 'POST',
    body: typeof govde === 'string' ? govde : JSON.stringify(govde),
    ...ek,
    headers: { ...JSON_BASLIK, ...(ek.headers ?? {}) },
  });

test('üç sütunlu D1 şeması mevcut sayaçları koruyarak bir kez yükseltilir', async () => {
  const sqlite = new DatabaseSync(':memory:');
  sqlite.exec(`CREATE TABLE dinleme (sanatci TEXT NOT NULL, ay TEXT NOT NULL,
    adet INTEGER NOT NULL DEFAULT 0, PRIMARY KEY (sanatci, ay)) WITHOUT ROWID`);
  sqlite.prepare('INSERT INTO dinleme VALUES (?, ?, ?)').run(ID, '2026-12', 17);
  const env = yerelEnv(sahteDb(sqlite));
  assert.equal((await handle(post({ sanatci: ID }), env, ARALIK)).status, 204);
  semayiYukselt(sqlite);
  env.GUNLUK_SINIR = '1';
  assert.equal((await handle(post({ sanatci: ID }), env, ARALIK)).status, 204);
  assert.equal(adet(env.DB, ID, '2026-12'), 18);
  assert.equal(sqlite.prepare('SELECT COUNT(*) AS n FROM d1_migrations').get().n, readdirSync(new URL('./migrations/', import.meta.url)).length);
});

test('ay sunucu saatinden UTC olarak türetilir', () => {
  assert.equal(ayBul(ARALIK), '2026-12');
  assert.equal(ayBul(OCAK), '2027-01');
  assert.equal(ayBul(new Date('2026-06-30T23:59:59-05:00')), '2026-07');
});

test('geçerli dinleme 204 döner ve sayacı atomik upsert ile artırır', async () => {
  const env = yerelEnv();
  for (let i = 0; i < 3; i++) {
    const r = await handle(post({ sanatci: ID }), env, ARALIK);
    assert.equal(r.status, 204);
    assert.equal(await r.text(), '');
  }
  assert.equal(adet(env.DB, ID, '2026-12'), 3);
  await handle(post({ sanatci: ID }), env, OCAK);
  assert.equal(adet(env.DB, ID, '2027-01'), 1);
});

test('istemcinin gönderdiği ay yok sayılır', async () => {
  const env = yerelEnv();
  const r = await handle(post({ sanatci: ID, ay: '1999-01' }), env, ARALIK);
  assert.equal(r.status, 204);
  assert.equal(satirSayisi(env.DB), 1);
  assert.equal(adet(env.DB, ID, '2026-12'), 1);
  assert.equal(adet(env.DB, ID, '1999-01'), undefined);
});

test('geçersiz kimlik ve bozuk gövde reddedilir', async () => {
  const env = yerelEnv();
  const kotu = [
    { sanatci: 'UCkisa' },
    { sanatci: 'ucabcdefghijklmnopqrstuv' },
    { sanatci: `${ID}x` },
    { sanatci: 'UCabcdefghijklmnopqrstu!' },
    { sanatci: 42 },
    { sanatci: [ID] },
    {},
    [],
    null,
    '{bozuk',
    '',
  ];
  for (const g of kotu) {
    const r = await handle(post(typeof g === 'string' ? g : JSON.stringify(g)), env, ARALIK);
    assert.equal(r.status, 400, JSON.stringify(g));
  }
  assert.equal(satirSayisi(env.DB), 0);
});

test('gövde 1 KB ile sınırlıdır', async () => {
  const env = yerelEnv();
  const buyuk = JSON.stringify({ sanatci: ID, doldur: 'x'.repeat(1100) });
  assert.equal((await handle(post(buyuk), env, ARALIK)).status, 413);
  // Content-Length yalan söylese de akış sınırı uygulanır.
  const akis = new Request(`${URL_BASE}/v1/dinleme`, {
    method: 'POST',
    headers: JSON_BASLIK,
    body: new ReadableStream({
      start(c) {
        c.enqueue(new TextEncoder().encode(buyuk));
        c.close();
      },
    }),
    duplex: 'half',
  });
  assert.equal((await handle(akis, env, ARALIK)).status, 413);
  assert.equal(satirSayisi(env.DB), 0);
});

test('GET geçerli ay için sayıyı ve önbellek başlığını döner', async () => {
  const env = yerelEnv();
  await handle(post({ sanatci: ID }), env, ARALIK);
  await handle(post({ sanatci: ID }), env, ARALIK);
  const r = await handle(new Request(`${URL_BASE}/v1/sanatci/${ID}`), env, ARALIK);
  assert.equal(r.status, 200);
  assert.equal(r.headers.get('Cache-Control'), 'public, max-age=300');
  assert.deepEqual(await r.json(), { ay: '2026-12', dinlenme: 2 });
  const yeniAy = await handle(new Request(`${URL_BASE}/v1/sanatci/${ID}`), env, OCAK);
  assert.deepEqual(await yeniAy.json(), { ay: '2027-01', dinlenme: 0 });
});

test('GET geçersiz kimliği reddeder', async () => {
  const env = yerelEnv();
  const r = await handle(new Request(`${URL_BASE}/v1/sanatci/UCkisa`), env, ARALIK);
  assert.equal(r.status, 400);
  assert.equal(r.headers.get('Cache-Control'), null);
});

test('başka yol 404, başka yöntem 405; CORS başlığı yok', async () => {
  const env = yerelEnv();
  for (const yol of ['/', '/v1', '/v1/dinleme/x', '/v1/sanatci', '/v1/sanatci/a/b', '/admin']) {
    assert.equal((await handle(new Request(URL_BASE + yol), env, ARALIK)).status, 404, yol);
  }
  const get = await handle(new Request(`${URL_BASE}/v1/dinleme`), env, ARALIK);
  assert.equal(get.status, 405);
  assert.equal(get.headers.get('Allow'), 'POST');
  const del = await handle(new Request(`${URL_BASE}/v1/sanatci/${ID}`, { method: 'POST', body: '{}', headers: JSON_BASLIK }), env, ARALIK);
  assert.equal(del.status, 405);
  assert.equal(del.headers.get('Allow'), 'GET');
  const secenek = await handle(new Request(`${URL_BASE}/v1/dinleme`, { method: 'OPTIONS' }), env, ARALIK);
  assert.equal(secenek.status, 405);
  for (const r of [get, del, secenek, await handle(post({ sanatci: ID }), env, ARALIK)]) {
    assert.equal([...r.headers.keys()].some((k) => k.startsWith('access-control-')), false);
  }
});

test('yazma hız sınırı aşılınca 429 döner ve IP saklanmaz', async () => {
  const anahtarlar = [];
  const sinir = {
    async limit({ key }) {
      anahtarlar.push(key);
      return { success: anahtarlar.length <= 2 };
    },
  };
  const env = { DB: sahteDb(), SINIR_YAZ: sinir };
  const istek = () => post({ sanatci: ID }, { headers: { 'CF-Connecting-IP': '203.0.113.9' } });
  assert.equal((await handle(istek(), env, ARALIK)).status, 204);
  assert.equal((await handle(istek(), env, ARALIK)).status, 204);
  const reddedilen = await handle(istek(), env, ARALIK);
  assert.equal(reddedilen.status, 429);
  assert.equal(adet(env.DB, ID, '2026-12'), 2);
  assert.deepEqual(new Set(anahtarlar), new Set(['yaz:203.0.113.9']));
  // IP veritabanına hiçbir biçimde yazılmaz.
  assert.equal(JSON.stringify(env.DB.sqlite.prepare('SELECT * FROM dinleme').all()).includes('203.0.113.9'), false);

});

test('veritabanı hatası 500 döner ve ayrıntı sızdırmaz', async () => {
  const env = {
    YEREL_GELISTIRME: '1',
    DB: {
      prepare() {
        throw new Error('gizli ayrıntı ' + ID);
      },
    },
  };
  const r = await handle(post({ sanatci: ID }), env, ARALIK);
  assert.equal(r.status, 500);
  assert.equal((await r.text()).includes(ID), false);
});

test('varsayılan dışa aktarım fetch sunar', async () => {
  const env = yerelEnv();
  const r = await worker.fetch(post({ sanatci: ID }), env);
  assert.equal(r.status, 204);
  assert.equal(adet(env.DB, ID, ayBul()), 1);
});

test('sınırlayıcı bağlaması hata verirse kapalı davranır (503), yazılmaz', async () => {
  const bozuk = { limit: async () => { throw new Error('arıza'); } };
  const env = { DB: sahteDb(), SINIR: bozuk, SINIR_YAZ: bozuk };
  const r = await handle(post({ sanatci: ID }), env, ARALIK);
  assert.equal(r.status, 503);
  assert.equal(satirSayisi(env.DB), 0);
  const g = await handle(new Request(`${URL_BASE}/v1/sanatci/${ID}`), env, ARALIK);
  assert.equal(g.status, 503);
});

test('okuma ve yazma ayrı hız kovalarını kullanır', async () => {
  const anahtarlar = [];
  const kayit = { limit: async ({ key }) => (anahtarlar.push(key), { success: true }) };
  const env = { DB: sahteDb(), SINIR: kayit, SINIR_YAZ: kayit };
  await handle(new Request(`${URL_BASE}/v1/sanatci/${ID}`, { headers: { 'CF-Connecting-IP': '1.2.3.4' } }), env, ARALIK);
  await handle(post({ sanatci: ID }, { headers: { 'CF-Connecting-IP': '1.2.3.4' } }), env, ARALIK);
  assert.deepEqual(anahtarlar, ['oku:1.2.3.4', 'yaz:1.2.3.4']);
});

test('sanatçı başına günlük artış sınırı aşılınca sayaç artmaz ama 204 döner', async () => {
  const env = { ...yerelEnv(), GUNLUK_SINIR: '3' };
  for (let i = 0; i < 5; i++) {
    assert.equal((await handle(post({ sanatci: ID }), env, ARALIK)).status, 204);
  }
  assert.equal(adet(env.DB, ID, '2026-12'), 3);
  // Ertesi gün (aynı ay) sınır yenilenir.
  const ertesi = new Date('2026-12-31T23:59:59Z');
  const ayniAyYeniGun = new Date('2026-12-30T00:00:00Z');
  await handle(post({ sanatci: ID }), env, ayniAyYeniGun);
  assert.equal(adet(env.DB, ID, '2026-12'), 4);
  assert.ok(ertesi > ayniAyYeniGun);
});

test('cron temizliği 13 aydan eski sanatçı satırlarını siler, şarkı toplamlarına dokunmaz', async () => {
  const env = yerelEnv();
  env.DB.sqlite.exec(
    `INSERT INTO dinleme (sanatci, ay, adet) VALUES ('${ID}', '2025-01', 5), ('${ID}', '2026-06', 7), ('${ID}', '2026-12', 9)`,
  );
  env.DB.sqlite.exec(`INSERT INTO sarki_dinleme (sarki, ay, gun) VALUES
    ('AAAAAAAAAAA', '2025-10', '2025-10-31'), ('BBBBBBBBBBB', '2025-11', '2025-11-01'),
    ('CCCCCCCCCCC', '2026-12', '2026-12-31')`);
  await temizle(env, ARALIK);
  assert.equal(adet(env.DB, ID, '2025-01'), undefined);
  assert.equal(adet(env.DB, ID, '2026-06'), 7);
  assert.equal(adet(env.DB, ID, '2026-12'), 9);
  assert.ok(sarkiSatiri(env.DB, 'AAAAAAAAAAA'));
  assert.ok(sarkiSatiri(env.DB, 'BBBBBBBBBBB'));
  assert.ok(sarkiSatiri(env.DB, 'CCCCCCCCCCC'));
  assert.deepEqual(env.DB.sqlite.prepare('SELECT gun FROM yeni_sarki_gunluk').all().map((r) => r.gun), ['2026-12-31']);
});

const geri = (govde, ek = {}) =>
  new Request(`${URL_BASE}/v1/geri-bildirim`, {
    method: 'POST',
    body: typeof govde === 'string' ? govde : JSON.stringify(govde),
    ...ek,
    headers: { ...JSON_BASLIK, ...(ek.headers ?? {}) },
  });
const geriSatirlari = (db) => db.sqlite.prepare('SELECT * FROM geri_bildirim').all();

test('bağlama yokken yazma uçları da GET de yalnız açık yerel geliştirme izniyle çalışır', async () => {
  const env = yerelEnv();
  for (const bayrak of [undefined, '0', 'true']) {
    env.YEREL_GELISTIRME = bayrak;
    assert.equal((await handle(post({ sanatci: ID }), env, ARALIK)).status, 503);
    assert.equal((await handle(geri({ puan: 5, surum: '1' }), env, ARALIK)).status, 503);
    for (const yol of [`/v1/sanatci/${ID}`, `/v1/sarki/${VIDEO}`, `/v1/sarkilar?idler=${VIDEO}`]) {
      assert.equal((await handle(new Request(URL_BASE + yol), env, ARALIK)).status, 503, yol);
    }
  }
  assert.equal(satirSayisi(env.DB), 0);
  assert.equal(geriSatirlari(env.DB).length, 0);
  env.YEREL_GELISTIRME = '1';
  assert.equal((await handle(new Request(`${URL_BASE}/v1/sanatci/${ID}`), env, ARALIK)).status, 200);
  assert.equal((await handle(post({ sanatci: ID }), env, ARALIK)).status, 204);
  assert.equal((await handle(geri({ puan: 5, surum: '1' }), env, ARALIK)).status, 204);
});

test('geri bildirim doğrulaması: puan, metin ve sürüm', () => {
  assert.deepEqual(geriBildirimDogrula({ puan: 5, surum: '0.1.1' }), { puan: 5, metin: '', surum: '0.1.1' });
  assert.deepEqual(geriBildirimDogrula({ puan: 1, metin: '  güzel  ', surum: '1.0' }), { puan: 1, metin: 'güzel', surum: '1.0' });
  assert.ok(geriBildirimDogrula({ puan: 3, metin: 'ş'.repeat(2000), surum: '1' }));
  for (const kotu of [
    null, [], 'x', {},
    { puan: 0, surum: '1' }, { puan: 6, surum: '1' }, { puan: 2.5, surum: '1' }, { puan: '3', surum: '1' },
    { puan: 3 }, { puan: 3, surum: '' }, { puan: 3, surum: 'x'.repeat(21) }, { puan: 3, surum: 'a b' },
    { puan: 3, surum: '1', metin: 5 }, { puan: 3, surum: '1', metin: 'a'.repeat(2001) },
  ]) {
    assert.equal(geriBildirimDogrula(kotu), null, JSON.stringify(kotu));
  }
});

test('POST /v1/geri-bildirim kaydeder, 204 döner, IP ve UA saklamaz', async () => {
  const env = yerelEnv();
  const r = await handle(
    geri({ puan: 4, metin: 'Süper', surum: '0.1.1' }, { headers: { 'CF-Connecting-IP': '198.51.100.7', 'User-Agent': 'GizliUA' } }),
    env,
    ARALIK,
  );
  assert.equal(r.status, 204);
  const satirlar = geriSatirlari(env.DB);
  assert.equal(satirlar.length, 1);
  assert.equal(satirlar[0].puan, 4);
  assert.equal(satirlar[0].tarih, '2026-12-31T23:59:59.000Z');
  const dokum = JSON.stringify(satirlar);
  assert.equal(dokum.includes('198.51.100.7') || dokum.includes('GizliUA'), false);
});

test('geçersiz geri bildirim 400, büyük gövde 413, kayıt yok', async () => {
  const env = yerelEnv();
  assert.equal((await handle(geri({ puan: 9, surum: '1' }), env, ARALIK)).status, 400);
  assert.equal((await handle(geri('{bozuk'), env, ARALIK)).status, 400);
  assert.equal((await handle(geri({ puan: 3, surum: '1', metin: 'x'.repeat(13000) }), env, ARALIK)).status, 413);
  assert.equal((await handle(new Request(`${URL_BASE}/v1/geri-bildirim`), env, ARALIK)).status, 405);
  assert.equal(geriSatirlari(env.DB).length, 0);
});

test('geri bildirim kendi hız kovasını ve günlük üst sınırı kullanır', async () => {
  const anahtarlar = [];
  const env = { DB: sahteDb(), SINIR_GERI: { limit: async ({ key }) => (anahtarlar.push(key), { success: true }) } };
  await handle(geri({ puan: 5, surum: '1' }, { headers: { 'CF-Connecting-IP': '9.9.9.9' } }), env, ARALIK);
  assert.deepEqual(anahtarlar, ['geri:9.9.9.9']);
  env.DB.sqlite.exec(
    `WITH RECURSIVE n(i) AS (SELECT 1 UNION ALL SELECT i + 1 FROM n WHERE i < ${GUNLUK_GERI_BILDIRIM})
     INSERT INTO geri_bildirim (puan, metin, surum, tarih) SELECT 3, '', '1', '2026-12-31T10:00:00.000Z' FROM n`,
  );
  assert.equal((await handle(geri({ puan: 5, surum: '1' }), env, ARALIK)).status, 429);
});

test('eşzamanlı geri bildirimlerde son günlük yuvayı yalnız bir istek ve iletim kullanır', async () => {
  const env = { ...yerelEnv(), DISCORD_WEBHOOK: 'https://discord.test/webhook' };
  env.DB.sqlite.exec(
    `WITH RECURSIVE n(i) AS (SELECT 1 UNION ALL SELECT i + 1 FROM n WHERE i < ${GUNLUK_GERI_BILDIRIM - 1})
     INSERT INTO geri_bildirim (puan, metin, surum, tarih) SELECT 3, '', '1', '2026-12-31T10:00:00.000Z' FROM n`,
  );
  let iletim = 0;
  const gonder = async () => { iletim++; };
  const istek = () => geri({ puan: 5, surum: '1' });
  const yanitlar = await Promise.all([handle(istek(), env, ARALIK, gonder), handle(istek(), env, ARALIK, gonder)]);
  assert.deepEqual(yanitlar.map((r) => r.status).sort(), [204, 429]);
  assert.equal(geriSatirlari(env.DB).length, GUNLUK_GERI_BILDIRIM);
  assert.equal(iletim, 1);
  assert.equal((await handle(istek(), env, OCAK, gonder)).status, 204);
});

test('DISCORD_WEBHOOK varsa kısa bir embed iletilir; yoksa hiçbir şey çağrılmaz', async () => {
  const cagrilar = [];
  const fetcher = async (url, init) => (cagrilar.push({ url, init }), new Response(null, { status: 204 }));
  const env = yerelEnv();
  await handle(geri({ puan: 2, metin: '@everyone merhaba', surum: '1.2' }), env, ARALIK, fetcher);
  assert.equal(cagrilar.length, 0);
  env.DISCORD_WEBHOOK = 'https://discord.test/api/webhooks/gizli';
  const r = await handle(geri({ puan: 2, metin: '@everyone merhaba', surum: '1.2' }), env, ARALIK, fetcher);
  assert.equal(r.status, 204);
  assert.equal(cagrilar.length, 1);
  assert.equal(cagrilar[0].url, env.DISCORD_WEBHOOK);
  const govde = JSON.parse(cagrilar[0].init.body);
  assert.deepEqual(govde.allowed_mentions, { parse: [] });
  assert.equal(govde.embeds[0].fields[0].value, '★★☆☆☆');
  // İletim hata verse bile geri bildirim kayıtlıdır ve 204 döner.
  const bozuk = async () => { throw new Error('ağ'); };
  assert.equal((await handle(geri({ puan: 1, surum: '1' }), env, ARALIK, bozuk)).status, 204);
  assert.equal(geriSatirlari(env.DB).length, 3);
});

const VIDEO = 'dQw4w9WgXcQ';
const sarkiSatiri = (db, id) => db.sqlite.prepare('SELECT * FROM sarki_dinleme WHERE sarki = ?').get(id);

test('şarkı kimliği doğrulanır: yanlış biçim 400, yazım yapılmaz', async () => {
  const env = yerelEnv();
  for (const kotu of ['kisa', `${VIDEO}Q`, `${VIDEO}\n`, 'dQw4w9WgXc!', 'dQw4w9WgXcŞ', '', 42, null, [VIDEO]]) {
    const r = await handle(post({ sanatci: ID, sarki: kotu }), env, ARALIK);
    assert.equal(r.status, 400, JSON.stringify(kotu));
  }
  assert.equal(satirSayisi(env.DB), 0);
  assert.equal(sarkiSatiri(env.DB, 'kisa'), undefined);
  assert.equal(env.DB.sqlite.prepare('SELECT COUNT(*) AS n FROM yeni_sarki_gunluk').get().n, 0);
});

test('küresel yeni şarkı kotası atomiktir, mevcut şarkılar sayılır ve UTC gününde yenilenir', async () => {
  const env = yerelEnv();
  env.DB.sqlite.exec(`WITH RECURSIVE n(i) AS (SELECT 1 UNION ALL SELECT i + 1 FROM n WHERE i < ${GUNLUK_YENI_SARKI - 1})
    INSERT INTO sarki_dinleme (sarki, ay, gun)
    SELECT printf('A%010d', i), '2026-12', '2026-12-31' FROM n`);
  const aday = [VIDEO, 'AAAAAAAAAAA'];
  const sanatci = [ID, 'UCABCDEFGHIJKLMNOPQRSTUV'];
  const yanitlar = await Promise.all(aday.map((sarki, i) => handle(post({ sanatci: sanatci[i], sarki }), env, ARALIK)));
  assert.deepEqual(yanitlar.map((r) => r.status), [204, 204]);
  assert.equal(env.DB.sqlite.prepare('SELECT COUNT(*) AS n FROM sarki_dinleme').get().n, GUNLUK_YENI_SARKI);
  assert.deepEqual(sanatci.map((id) => adet(env.DB, id, '2026-12')), [1, 1]);
  const [mevcut, bekleyen] = sarkiSatiri(env.DB, aday[0]) ? aday : aday.toReversed();
  await handle(post({ sanatci: ID, sarki: mevcut }), env, ARALIK);
  assert.equal(sarkiSatiri(env.DB, mevcut).toplam, 2);
  assert.equal(sarkiSatiri(env.DB, bekleyen), undefined);
  await handle(post({ sanatci: ID, sarki: bekleyen }), env, OCAK);
  assert.equal(sarkiSatiri(env.DB, bekleyen).toplam, 1);
});

test('şarkı sanatçıyla birlikte artar; şarkısız istek yalnız sanatçıyı artırır', async () => {
  const env = yerelEnv();
  assert.equal((await handle(post({ sanatci: ID, sarki: VIDEO }), env, ARALIK)).status, 204);
  assert.equal((await handle(post({ sanatci: ID, sarki: VIDEO }), env, ARALIK)).status, 204);
  assert.equal((await handle(post({ sanatci: ID }), env, ARALIK)).status, 204);
  assert.equal(adet(env.DB, ID, '2026-12'), 3);
  const satir = sarkiSatiri(env.DB, VIDEO);
  assert.equal(satir.toplam, 2);
  assert.equal(satir.ay_adet, 2);
  // Yeni ayda ay sayısı sıfırdan başlar, tüm zamanlar korunur.
  await handle(post({ sanatci: ID, sarki: VIDEO }), env, OCAK);
  const yeni = sarkiSatiri(env.DB, VIDEO);
  assert.equal(yeni.toplam, 3);
  assert.equal(yeni.ay_adet, 1);
  assert.equal(yeni.ay, '2027-01');
});

test('GET /v1/sarki/<id> bu ay ve tüm zamanları döner; bilinmeyen şarkı sıfır', async () => {
  const env = yerelEnv();
  await handle(post({ sanatci: ID, sarki: VIDEO }), env, ARALIK);
  await handle(post({ sanatci: ID, sarki: VIDEO }), env, ARALIK);
  const r = await handle(new Request(`${URL_BASE}/v1/sarki/${VIDEO}`), env, ARALIK);
  assert.equal(r.status, 200);
  assert.equal(r.headers.get('Cache-Control'), 'public, max-age=300');
  assert.deepEqual(await r.json(), { ay: '2026-12', dinlenme: 2, toplam: 2 });
  const yeniAy = await handle(new Request(`${URL_BASE}/v1/sarki/${VIDEO}`), env, OCAK);
  assert.deepEqual(await yeniAy.json(), { ay: '2027-01', dinlenme: 0, toplam: 2 });
  const yok = await handle(new Request(`${URL_BASE}/v1/sarki/AAAAAAAAAAA`), env, ARALIK);
  assert.deepEqual(await yok.json(), { ay: '2026-12', dinlenme: 0, toplam: 0 });
  assert.equal((await handle(new Request(`${URL_BASE}/v1/sarki/kisa`), env, ARALIK)).status, 400);
});

test('GET /v1/sarkilar toplu sorgu: doğrulama, yalnız bilinenler, en çok 50', async () => {
  const env = yerelEnv();
  await handle(post({ sanatci: ID, sarki: VIDEO }), env, ARALIK);
  const al = (q) => handle(new Request(`${URL_BASE}/v1/sarkilar?idler=${q}`), env, ARALIK);
  const r = await al(`${VIDEO},AAAAAAAAAAA,${VIDEO}`);
  assert.equal(r.status, 200);
  assert.deepEqual(await r.json(), { ay: '2026-12', sarkilar: { [VIDEO]: { dinlenme: 1, toplam: 1 } } });
  assert.equal((await al('')).status, 400);
  assert.equal((await al(`${VIDEO},kisa`)).status, 400);
  const elli = Array.from({ length: 50 }, (_, i) => String(i).padStart(11, 'a')).join(',');
  assert.equal((await al(elli)).status, 200);
  assert.equal((await al(`${elli},bbbbbbbbbbb`)).status, 400);
});

test('şarkı günlük sınırı: aşılınca toplam artmaz', async () => {
  const env = { ...yerelEnv(), GUNLUK_SINIR: '2' };
  for (let i = 0; i < 4; i++) await handle(post({ sanatci: ID, sarki: VIDEO }), env, ARALIK);
  assert.equal(sarkiSatiri(env.DB, VIDEO).toplam, 2);
  assert.equal(adet(env.DB, ID, '2026-12'), 2);
});

const butceSatiri = (db, anahtar) => db.sqlite.prepare('SELECT adet FROM butce WHERE anahtar = ?').get(anahtar)?.adet;

test('POST Content-Type application/json değilse 415, hiçbir şey yazılmaz', async () => {
  const env = yerelEnv();
  // Gövde string olduğunda başlık verilmezse Request kendiliğinden text/plain atar.
  for (const baslik of [{ 'Content-Type': 'text/plain' }, { 'Content-Type': 'application/x-www-form-urlencoded' }, {}]) {
    const istek = (yol) => new Request(`${URL_BASE}${yol}`, {
      method: 'POST', body: JSON.stringify({ sanatci: ID, puan: 5, surum: '1' }), headers: baslik,
    });
    assert.equal((await handle(istek('/v1/dinleme'), env, ARALIK)).status, 415);
    assert.equal((await handle(istek('/v1/geri-bildirim'), env, ARALIK)).status, 415);
  }
  assert.equal(satirSayisi(env.DB), 0);
  assert.equal(geriSatirlari(env.DB).length, 0);
  assert.equal(butceSatiri(env.DB, 'yazim:2026-12-31'), undefined);
  const charset = post({ sanatci: ID }, { headers: { 'Content-Type': 'Application/JSON; charset=utf-8' } });
  assert.equal((await handle(charset, env, ARALIK)).status, 204);
});

test('küresel yazım bütçesi: dolunca 503 kapasite, yazım yok, ertesi gün yenilenir', async () => {
  // Yalnız sanatçı 2, şarkılı 5, geri bildirim 3 birim harcar; üst sınır 12.
  const env = { ...yerelEnv(), GUNLUK_YAZIM_BUTCESI: '12' };
  assert.equal((await handle(post({ sanatci: ID }), env, ARALIK)).status, 204); // 2
  assert.equal((await handle(post({ sanatci: ID, sarki: VIDEO }), env, ARALIK)).status, 204); // 7
  assert.equal((await handle(geri({ puan: 5, surum: '1' }), env, ARALIK)).status, 204); // 10
  const dolu = await handle(post({ sanatci: ID, sarki: VIDEO }), env, ARALIK); // 15 > 12
  assert.equal(dolu.status, 503);
  assert.deepEqual(await dolu.json(), { hata: 'kapasite' });
  assert.equal(adet(env.DB, ID, '2026-12'), 2);
  assert.equal((await handle(post({ sanatci: ID }), env, ARALIK)).status, 204); // 12
  assert.equal(butceSatiri(env.DB, 'yazim:2026-12-31'), 12);
  assert.equal((await handle(post({ sanatci: ID }), env, ARALIK)).status, 503);
  assert.equal((await handle(geri({ puan: 4, surum: '1' }), env, ARALIK)).status, 503);
  assert.equal(geriSatirlari(env.DB).length, 1);
  assert.equal((await handle(post({ sanatci: ID }), env, OCAK)).status, 204);
});

test('bütçe harcaması eşzamanlı isteklerde sınırı aşmaz', async () => {
  const env = { ...yerelEnv(), GUNLUK_YAZIM_BUTCESI: '6' };
  const yanitlar = await Promise.all(Array.from({ length: 5 }, () => handle(post({ sanatci: ID }), env, ARALIK)));
  assert.equal(yanitlar.filter((r) => r.status === 204).length, 3);
  assert.equal(yanitlar.filter((r) => r.status === 503).length, 2);
  assert.equal(butceSatiri(env.DB, 'yazim:2026-12-31'), 6);
});

test('günlük sanatçı kotası dolunca satır yeniden yazılmaz', async () => {
  const env = { ...yerelEnv(), GUNLUK_SINIR: '2' };
  for (let i = 0; i < 4; i++) await handle(post({ sanatci: ID }), env, ARALIK);
  assert.equal(adet(env.DB, ID, '2026-12'), 2);
  const once = env.DB.sqlite.prepare('SELECT total_changes() AS n').get().n;
  await env.DB.prepare(UPSERT_SQL).bind(ID, '2026-12', '2026-12-31', 2, 2000).run();
  assert.equal(env.DB.sqlite.prepare('SELECT total_changes() AS n').get().n, once);
});

test('yeni sanatçı satırı kotası: mevcut sanatçılar sayılır, gün değişince yenilenir', async () => {
  const env = { ...yerelEnv(), GUNLUK_YENI_SANATCI: '2' };
  const kimlik = (n) => `UC${String(n).padStart(22, 'a')}`;
  for (let n = 1; n <= 4; n++) assert.equal((await handle(post({ sanatci: kimlik(n) }), env, ARALIK)).status, 204);
  assert.equal(satirSayisi(env.DB), 2);
  assert.equal(adet(env.DB, kimlik(3), '2026-12'), undefined);
  await handle(post({ sanatci: kimlik(1) }), env, ARALIK);
  assert.equal(adet(env.DB, kimlik(1), '2026-12'), 2);
  await handle(post({ sanatci: kimlik(3) }), env, OCAK);
  assert.equal(adet(env.DB, kimlik(3), '2027-01'), 1);
  // Sanatçı kotası dolu olsa da şarkı satırı yine sayılır.
  await handle(post({ sanatci: kimlik(9), sarki: VIDEO }), env, ARALIK);
  assert.equal(sarkiSatiri(env.DB, VIDEO).toplam, 1);
});

test('yazma ve geri bildirim ayrı bağlamalar kullanır; wrangler.jsonc düşük sınırları tanımlar', async () => {
  const anahtarlar = [];
  const baglama = (ad) => ({ limit: async ({ key }) => (anahtarlar.push(`${ad}/${key}`), { success: true }) });
  const env = { DB: sahteDb(), SINIR: baglama('oku'), SINIR_YAZ: baglama('yaz'), SINIR_GERI: baglama('geri') };
  const ip = { headers: { 'CF-Connecting-IP': '5.6.7.8' } };
  await handle(post({ sanatci: ID }, ip), env, ARALIK);
  await handle(geri({ puan: 5, surum: '1' }, ip), env, ARALIK);
  assert.deepEqual(anahtarlar, ['yaz/yaz:5.6.7.8', 'geri/geri:5.6.7.8']);
  const cfg = wranglerOku();
  const sinirlar = Object.fromEntries(cfg.ratelimits.map((r) => [r.name, [r.namespace_id, r.simple.limit, r.simple.period]]));
  // Çökme raporu dalı kendi vars/bağlamalarını ekleyebilir: yalnız bu dalın temel üçlüsü sabitlenir.
  for (const [ad, beklenen] of Object.entries({
    SINIR: ['1001', 30, 60], SINIR_YAZ: ['1002', 10, 60], SINIR_GERI: ['1003', 3, 60],
  })) assert.deepEqual(sinirlar[ad], beklenen, ad);
});

function wranglerOku() {
  const jsonc = readFileSync(new URL('./wrangler.jsonc', import.meta.url), 'utf8');
  return JSON.parse(jsonc.replace(/^\s*\/\/.*$/gm, ''));
}

test('wrangler.jsonc: D1, cron, observability kapalı, gizli değer ve YEREL_GELISTIRME yok', () => {
  const cfg = wranglerOku();
  assert.equal(cfg.d1_databases[0].binding, 'DB');
  assert.equal(cfg.d1_databases[0].database_name, 'flowy-sayac');
  assert.equal(cfg.d1_databases[0].migrations_dir, 'migrations');
  assert.equal(cfg.observability.enabled, false);
  assert.deepEqual(cfg.triggers.crons, ['0 3 * * 1', '* * * * *']);
  assert.equal('YEREL_GELISTIRME' in cfg.vars, false);
  assert.equal(JSON.stringify(cfg).includes('DISCORD_WEBHOOK'), false);
  // 0004 numarası oyun-cokme dalındaki 0004_cokme.sql'e aittir; bu dalın dosyası 0005'tir.
  const dosyalar = readdirSync(new URL('./migrations/', import.meta.url)).sort();
  assert.deepEqual(dosyalar.slice(0, 3), [
    '0001_sanatci_gunluk.sql', '0002_geri_bildirim_ve_sarki.sql', '0003_butce_ve_sanatci_kotasi.sql',
  ]);
  assert.ok(dosyalar.includes('0005_birlikte_dinle.sql'));
  assert.ok(!dosyalar.includes('0004_birlikte_dinle.sql'));
  assert.equal(new Set(dosyalar.map((d) => d.slice(0, 4))).size, dosyalar.length, 'migration numaraları benzersiz');
});

const discordEnv = () => ({ ...yerelEnv(), DISCORD_WEBHOOK: 'https://discord.test/api/webhooks/gizli' });

test('Discord iletimi saatlik üst sınırı aşmaz; fazlası saklanır, yeni saatte yenilenir', async () => {
  const env = { ...discordEnv(), DISCORD_SAATLIK: '2' };
  let iletim = 0;
  const gonder = async () => { iletim++; return new Response(null, { status: 204 }); };
  for (let i = 0; i < 5; i++) assert.equal((await handle(geri({ puan: 3, surum: '1' }), env, ARALIK, gonder)).status, 204);
  assert.equal(iletim, 2);
  assert.equal(geriSatirlari(env.DB).length, 5);
  await handle(geri({ puan: 3, surum: '1' }), env, new Date('2027-01-01T00:00:00Z'), gonder);
  assert.equal(iletim, 3);
});

test('Discord iletimi waitUntil ile arka planda yapılır; yanıt onu beklemez', async () => {
  const env = discordEnv();
  const bekleyen = [];
  let serbest;
  const kilit = new Promise((coz) => { serbest = coz; });
  let cagrildi = false;
  const gonder = async () => { cagrildi = true; await kilit; return new Response(null, { status: 204 }); };
  const ctx = { waitUntil: (p) => bekleyen.push(p) };
  const r = await handle(geri({ puan: 5, metin: 'merhaba', surum: '1' }), env, ARALIK, gonder, ctx);
  assert.equal(r.status, 204);
  assert.equal(bekleyen.length, 1);
  serbest();
  await Promise.all(bekleyen);
  assert.equal(cagrildi, true);
});

test('Discord metni biçimlendirmeden arındırılır, maskeli bağlantı ve ping kapalı, uzunluk sınırlı', async () => {
  const env = discordEnv();
  const gonderilen = [];
  const gonder = async (_u, init) => (gonderilen.push(JSON.parse(init.body)), new Response(null, { status: 204 }));
  const metin = '[tıkla](https://kotu.example) **kalın** @everyone `kod` ||gizli|| <@123>';
  await handle(geri({ puan: 1, metin, surum: '1' }), env, ARALIK, gonder);
  const aciklama = gonderilen[0].embeds[0].description;
  assert.equal(
    aciklama,
    '\\[tıkla\\]\\(https\\://kotu.example\\) \\*\\*kalın\\*\\* \\@everyone \\`kod\\` \\|\\|gizli\\|\\| \\<\\@123\\>',
  );
  assert.deepEqual(gonderilen[0].allowed_mentions, { parse: [] });
  await handle(geri({ puan: 1, metin: 'ş'.repeat(1900), surum: '1' }), env, ARALIK, gonder);
  assert.equal([...gonderilen[1].embeds[0].description].length, 1000);
  assert.equal(discordKacir('a_b\\c'), 'a\\_b\\\\c');
});

test('cron geri bildirimi 180 günden sonra budar; şarkı toplamları ve güncel bütçe satırları kalır', async () => {
  const env = yerelEnv();
  env.DB.sqlite.exec(`INSERT INTO geri_bildirim (puan, metin, surum, tarih) VALUES
    (3, '', '1', '2026-06-01T00:00:00.000Z'), (3, '', '1', '2026-07-05T00:00:00.000Z'), (3, '', '1', '2026-12-30T00:00:00.000Z')`);
  env.DB.sqlite.exec(`INSERT INTO sarki_dinleme (sarki, toplam, ay, ay_adet, gun) VALUES ('AAAAAAAAAAA', 777, '2024-01', 3, '2024-01-31')`);
  env.DB.sqlite.exec(`INSERT INTO butce (anahtar, adet, gun) VALUES ('yazim:2026-12-30', 5, '2026-12-30'), ('yazim:2026-12-31', 6, '2026-12-31')`);
  env.DB.sqlite.exec(`DELETE FROM yeni_sanatci_gunluk; INSERT INTO yeni_sanatci_gunluk (gun, adet) VALUES ('2026-12-30', 1)`);
  await temizle(env, ARALIK);
  assert.deepEqual(geriSatirlari(env.DB).map((r) => r.tarih), ['2026-07-05T00:00:00.000Z', '2026-12-30T00:00:00.000Z']);
  assert.equal(sarkiSatiri(env.DB, 'AAAAAAAAAAA').toplam, 777);
  assert.deepEqual(env.DB.sqlite.prepare('SELECT anahtar FROM butce').all().map((r) => r.anahtar), ['yazim:2026-12-31']);
  assert.equal(env.DB.sqlite.prepare('SELECT COUNT(*) AS n FROM yeni_sanatci_gunluk').get().n, 0);
  const plan = env.DB.sqlite.prepare("EXPLAIN QUERY PLAN DELETE FROM dinleme WHERE ay < '2025-11'").all();
  assert.ok(plan.some((r) => String(r.detail).includes('dinleme_ay')), JSON.stringify(plan));
});

const OTURUM_IP = (ip) => ozetIstek(OTURUM, OTURUM_DURUM, OTURUM_ANAHTAR, ip);
const sayaclar = (db, onek) => db.sqlite.prepare("SELECT COUNT(*) AS n FROM butce WHERE anahtar LIKE ?").get(onek + '%').n;

test('S2: yetkisiz GET dinleyen işaretini yazmaz; yanlış konuk anahtarı 403, bozuk biçim 401', async () => {
  const env = yerelEnv();
  assert.equal((await handle(oturumIstek(OTURUM, OTURUM_DURUM), env, ARALIK)).status, 204);
  const butce0 = butceSatiri(env.DB, OTURUM_BUTCE);
  for (const t of [2000, 4000, 6000]) {
    const r = await handle(new Request(URL_BASE + '/v1/oturum/' + OTURUM), env, new Date(ARALIK.getTime() + t));
    assert.equal(r.status, 200);
  }
  assert.equal(butceSatiri(env.DB, OTURUM_BUTCE), butce0);
  assert.deepEqual(await (await handle(new Request(URL_BASE + '/v1/oturum/' + OTURUM + '/dinleyen'), env, new Date(ARALIK.getTime() + 7000))).json(), { dinleyen: false });
  const yanlis = new Request(URL_BASE + '/v1/oturum/' + OTURUM, { headers: { Authorization: 'Bearer ' + 'd'.repeat(32) } });
  assert.equal((await handle(yanlis, env, ARALIK)).status, 403);
  const bozuk = new Request(URL_BASE + '/v1/oturum/' + OTURUM, { headers: { Authorization: 'Basic x' } });
  assert.equal((await handle(bozuk, env, ARALIK)).status, 401);
});

test('S2: konuk anahtarı yalnız ilk oluşturmada saklanır; eksikse yeni oturum 400', async () => {
  const env = yerelEnv();
  assert.equal((await handle(oturumIstek(OTURUM, JSON.stringify(OTURUM_DURUM)), env, ARALIK)).status, 400);
  assert.equal((await handle(oturumIstek(OTURUM, { ...OTURUM_DURUM, konuk: 'xyz' }), env, ARALIK)).status, 400);
  assert.equal(env.DB.sqlite.prepare('SELECT COUNT(*) AS n FROM dinleme_oturumu').get().n, 0);
  assert.equal((await handle(oturumIstek(OTURUM, { ...OTURUM_DURUM, konuk: 'f'.repeat(32) }), env, ARALIK)).status, 204);
  // Sonraki yayında konuk değiştirilemez: saklanan özet aynı kalır.
  const once = env.DB.sqlite.prepare('SELECT konuk FROM dinleme_oturumu').get().konuk;
  assert.equal((await handle(oturumIstek(OTURUM, { ...OTURUM_DURUM, konuk: 'a'.repeat(32) }), env, ARALIK)).status, 204);
  assert.equal(env.DB.sqlite.prepare('SELECT konuk FROM dinleme_oturumu').get().konuk, once);
  assert.match(once, /^[0-9a-f]{64}$/);
});

test('S3: eşzamanlı konuk okumaları işareti tek kez yazar ve bütçeden tek kez düşer', async () => {
  const env = yerelEnv();
  assert.equal((await handle(oturumIstek(OTURUM, OTURUM_DURUM), env, ARALIK)).status, 204);
  const butce0 = butceSatiri(env.DB, OTURUM_BUTCE);
  const t = new Date(ARALIK.getTime() - 1000); // aynı UTC günü
  const konukGet = () => new Request(URL_BASE + '/v1/oturum/' + OTURUM, { headers: { Authorization: 'Bearer ' + KONUK } });
  const sonuclar = await Promise.all(Array.from({ length: 15 }, () => handle(konukGet(), env, t)));
  assert.ok(sonuclar.every((r) => r.status === 200));
  assert.equal(butceSatiri(env.DB, OTURUM_BUTCE), butce0 + MALIYET_OKUMA);
});

test('S6: IP_TUZU yoksa üretimde oturum uçları 503 döner; hiçbir şey yazılmaz', async () => {
  const db = sahteDb();
  const r = await handle(oturumIstek(OTURUM, OTURUM_DURUM), { DB: db }, ARALIK);
  assert.equal(r.status, 503);
  assert.equal(db.sqlite.prepare('SELECT COUNT(*) AS n FROM dinleme_oturumu').get().n, 0);
  const okuma = await handle(new Request(URL_BASE + '/v1/oturum/' + OTURUM), { DB: db }, ARALIK);
  assert.equal(okuma.status, 503);
  assert.equal((await handle(oturumIstek(OTURUM, OTURUM_DURUM), yerelEnv(), ARALIK)).status, 204);
});

test('S1: oturum en çok 6 saat yaşar; sürekli yayın TTL’yi uzatsa bile bitiş acilis + ömür', async () => {
  const env = { ...yerelEnv(), IP_TUZU: 'tuz' };
  assert.equal((await handle(oturumIstek(OTURUM, OTURUM_DURUM), env, ARALIK)).status, 204);
  for (let dk = 1; dk < 360; dk++) {
    const at = new Date(ARALIK.getTime() + dk * 60_000);
    assert.equal((await handle(oturumIstek(OTURUM, OTURUM_DURUM), env, at)).status, 204, 'dk ' + dk);
  }
  const satir = env.DB.sqlite.prepare('SELECT bitis, acilis FROM dinleme_oturumu').get();
  assert.equal(satir.bitis, satir.acilis + OTURUM_OMUR);
  const omurSonu = new Date(satir.acilis + OTURUM_OMUR);
  assert.equal((await handle(oturumIstek(), env, new Date(omurSonu.getTime() - 1))).status, 200);
  assert.equal((await handle(oturumIstek(), env, omurSonu)).status, 404);
  assert.equal((await handle(oturumIstek(OTURUM, OTURUM_DURUM), env, omurSonu)).status, 403);
});

test('S1: IP kotası oturumlar arasında paylaşılır; aşılınca küresel bütçe harcanmaz', async () => {
  const env = { ...yerelEnv(), IP_TUZU: 'tuz', OTURUM_IP_GUNLUK_YAZIM: '10' };
  assert.equal((await handle(OTURUM_IP('3.3.3.3'), env, ARALIK)).status, 204); // yeni: 4
  assert.equal((await handle(OTURUM_IP('3.3.3.3'), env, ARALIK)).status, 204); // 7
  assert.equal((await handle(OTURUM_IP('3.3.3.3'), env, ARALIK)).status, 204); // 10
  const fazla = await handle(OTURUM_IP('3.3.3.3'), env, ARALIK); // 13 > 10
  assert.equal(fazla.status, 429);
  assert.equal(fazla.headers.get('Retry-After'), '3600');
  assert.equal(butceSatiri(env.DB, OTURUM_BUTCE), 10);
  // Başka IP aynı oturuma yazamaz (anahtar); ama kendi yeni oturumunu açabilir.
  const baskaOturum = ozetIstek('b'.repeat(32), OTURUM_DURUM, OTURUM_ANAHTAR, '4.4.4.4');
  assert.equal((await handle(baskaOturum, env, ARALIK)).status, 204);
  assert.equal(sayaclar(env.DB, 'ipyaz:') , 2);
});

test('S1: küresel bütçe doluyken yeni oturum 503 alır ve IP yeni-oturum kotası harcanmaz (B8)', async () => {
  const env = { ...yerelEnv(), IP_TUZU: 'tuz', OTURUM_YAZIM_BUTCESI: '3' };
  const r = await handle(OTURUM_IP('5.5.5.5'), env, ARALIK);
  assert.equal(r.status, 503);
  assert.equal(sayaclar(env.DB, 'yeniip:'), 0);
  assert.equal(sayaclar(env.DB, 'ipyaz:'), 0);
});

test('S7: {end:true} idempotenttir: ikinci bitirme yazmaz ve bütçe harcamaz', async () => {
  const env = yerelEnv();
  assert.equal((await handle(oturumIstek(OTURUM, OTURUM_DURUM), env, ARALIK)).status, 204);
  assert.equal((await handle(oturumIstek(OTURUM, { end: true }), env, ARALIK)).status, 204);
  const butce = butceSatiri(env.DB, OTURUM_BUTCE);
  assert.equal((await handle(oturumIstek(OTURUM, { end: true }), env, ARALIK)).status, 204);
  assert.equal(butceSatiri(env.DB, OTURUM_BUTCE), butce);
  assert.equal((await handle(oturumIstek(), env, ARALIK)).status, 404);
});

test('S1: oturum başına günlük yazma kotası (oturum satırında) aşılınca 429, küresel bütçe harcanmaz', async () => {
  // Yeni oturum 4 birim, her yayın 3 birim: 4 + 3 = 7 > 6 => ikinci yayın 429.
  const env = { ...yerelEnv(), IP_TUZU: 'tuz', OTURUM_GUNLUK_YAZMA: '6' };
  assert.equal((await handle(oturumIstek(OTURUM, OTURUM_DURUM), env, ARALIK)).status, 204);
  const butce = butceSatiri(env.DB, OTURUM_BUTCE);
  const fazla = await handle(oturumIstek(OTURUM, OTURUM_DURUM), env, ARALIK);
  assert.equal(fazla.status, 429);
  assert.equal(fazla.headers.get('Retry-After'), '3600');
  assert.equal(butceSatiri(env.DB, OTURUM_BUTCE), butce);
  // Ertesi UTC gününde kota yenilenir.
  assert.equal((await handle(oturumIstek(OTURUM, OTURUM_DURUM), env, OCAK)).status, 204);
});
