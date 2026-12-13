import assert from 'node:assert/strict';
import { readFileSync, readdirSync } from 'node:fs';
import { DatabaseSync } from 'node:sqlite';
import { test } from 'node:test';
import worker, {
  GUNLUK_COKME, ayBul, cokmeDogrula, COKME_ONAY, discordKacir, discordGovdesi, geriBildirimAciklamasi, geriBildirimDogrula, geriBildirimEmbed,
  handle, oturumZamanlandi, temizle,
} from './worker.js';
import {
  DO_GUNLUK_ISTEK_BUTCESI, DO_GUNLUK_YAZIM_BUTCESI, DO_GUNLUK_MISAFIR_BAGLANTI, MISAFIR_DO_ISTEK_PAYI, MISAFIR_DO_YAZIM_PAYI,
  OTURUM_MISAFIR_GUNLUK_ISTEK, GUNLUK_GERI_BILDIRIM, GUNLUK_YENI_SARKI,
  MALIYET_YENI, OTURUM_DO_ISTEK_PAYI, OTURUM_DO_YAZIM_PAYI, OTURUM_GUNLUK_OTURUM, OTURUM_MEZAR_SURESI,
  OTURUM_OMUR, OTURUM_YENI_IP_GUNLUK, UPSERT as UPSERT_SQL,
} from './sabitler.js';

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
  for (const [tur, id] of [['sarki', 'dQw4w9WgXcQ'], ['sanatci', ID], ['album', 'MPREb_a-b_12'],
    ['katil', 's2.a1.b2.dQw4w9WgXcQ.0.1.1....Ayse-1_x']]) {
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



const konukIstek = (id = OTURUM) => new Request(URL_BASE + '/v1/oturum/' + id, { headers: { Authorization: 'Bearer ' + KONUK } });
const OTURUM_BUTCE = 'oturum:2026-12-31';
const ozetIstek = (id, body, token, ip) => {
  const r = oturumIstek(id, body, token);
  if (ip) r.headers.set('CF-Connecting-IP', ip);
  return r;
};






test('oturum bağlamaları ve bütçe değişkenleri wrangler.jsonc ile tutarlı', () => {
  const cfg = wranglerOku();
  const sinirlar = Object.fromEntries(cfg.ratelimits.map((r) => [r.name, [r.namespace_id, r.simple.limit, r.simple.period]]));
  assert.deepEqual(sinirlar.SINIR_OTURUM_OKU, ['1004', 90, 60]);
  assert.deepEqual(sinirlar.SINIR_OTURUM_YAZ, ['1005', 30, 60]);
  assert.deepEqual(sinirlar.SINIR_OTURUM_KIMLIK, ['1006', 30, 60]);
  const kimlikler = cfg.ratelimits.map((r) => r.namespace_id);
  assert.equal(new Set(kimlikler).size, kimlikler.length, 'namespace_id benzersiz');
  assert.equal(cfg.vars.OTURUM_YAZIM_BUTCESI, '30000');
  assert.equal(cfg.vars.OTURUM_YENI_IP_GUNLUK, String(OTURUM_YENI_IP_GUNLUK));
  // Oturum bütçesi + sayaç bütçesi D1 ücretsiz planının günlük 100 bin satır yazımını aşmaz.
  assert.ok(Number(cfg.vars.OTURUM_YAZIM_BUTCESI) + Number(cfg.vars.GUNLUK_YAZIM_BUTCESI) <= 100_000);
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
  await handle(cokmePost(RAPOR, ip), env, ARALIK);
  assert.deepEqual(anahtarlar, ['yaz/yaz:5.6.7.8', 'geri/geri:5.6.7.8', 'geri/cokme:5.6.7.8']);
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
  assert.equal(cfg.vars.GUNLUK_COKME, '300');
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

function yeniRegex(d) { return (d.match(/\n/g) || []).length; }

test('embed: boşluklu boş satırlar ve \\r\\n sınırlanır; açıklama 4096 birimi geçmez', () => {
  const girdiler = [" \n".repeat(500), "a\n".repeat(500), "\r\n".repeat(1000), "*".repeat(2000)];
  for (const metin of girdiler) {
    const d = geriBildirimEmbed({ puan: 2, metin, surum: '1.0' }).description;
    assert.ok(d.length <= 4096, `uzunluk ${d.length}`);
    assert.ok(yeniRegex(d) <= 30, `satır sonu ${yeniRegex(d)}`);
    assert.ok(!d.includes('\r'), 'CR kalmamalı');
    assert.ok(!d.includes('\n\n\n'), 'üç satır sonu kalmamalı');
  }
  assert.equal(geriBildirimEmbed({ puan: 2, metin: '  \n  \n  ', surum: '1.0' }).description, '(metin yok)');
});

test('embed: satır sonu sınırı tam 30 olur, fazlası boşluğa döner', () => {
  const d = geriBildirimEmbed({ puan: 2, metin: 'a\n'.repeat(500), surum: '1.0' }).description;
  assert.equal(yeniRegex(d), 30);
  assert.ok(d.includes('a a'), 'fazla satır sonu boşluğa dönüşür');
});

test('webhook gövdesi: allowed_mentions boş, content yok, metin yalnız kaçırılmış embed açıklamasında', () => {
  const embed = geriBildirimEmbed({ puan: 1, metin: '@everyone <@&1>\n> alıntı', surum: '1.0' });
  const govde = discordGovdesi(embed);
  assert.deepEqual(govde.allowed_mentions, { parse: [] });
  assert.ok(!('content' in govde), 'content alanı olmamalı');
  assert.equal(govde.embeds.length, 1);
  const json = JSON.stringify(govde);
  assert.ok(!/[^\\]@everyone/.test(embed.description), 'everyone kaçırılmış');
  assert.ok(embed.description.includes('\\@everyone'));
  assert.ok(!/(^|\n)>/.test(embed.description));
  assert.ok(json.includes('"allowed_mentions":{"parse":[]}'));
});

test('geriBildirimAciklamasi: boş ve yalnız boşluk girdide boş döner', () => {
  assert.equal(geriBildirimAciklamasi('   \n\n  ').trim(), '');
});

test('geri bildirim embed: mention, markdown ve blok sözdizimi etkisizleşir; satır sonu okunur kalır', () => {
  const e = geriBildirimEmbed({ puan: 3, metin: '@everyone <@&1> <@2>\n> alıntı\n# başlık\n\n\n\n\nson', surum: '1.0' });
  const d = e.description;
  assert.ok(!/(^|[^\\])@everyone/.test(d), 'everyone etkisiz');
  assert.ok(!/(^|[^\\])<@/.test(d), 'kullanıcı/rol mention etkisiz');
  assert.ok(!/(^|\n)>/.test(d), 'blok alıntı kaçırılmış');
  assert.ok(!/(^|\n)#/.test(d), 'başlık kaçırılmış');
  assert.ok(d.includes('\n'), 'satır sonları korunur');
  assert.ok(!d.includes('\n\n\n'), 'art arda boş satır sınırlı');
  assert.ok(d.endsWith('son'));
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

// --- Çökme raporları (/v1/cokme) ---

const RAPOR = {
  version: '0.2.3',
  os: 'Windows 10.0.26300.1 (25H2)',
  kind: 'cokme',
  consent: 'cokme-v1',
  message: 'index out of bounds\nkonum: src/a.rs:1',
  backtrace: '0: flowy::a\n1: flowy::b',
  log_tail: '2026-12-12T00:00:00.000Z [uyarı] x',
};

function cokmePost(govde, ek = {}) {
  return new Request(`${URL_BASE}/v1/cokme`, {
    method: 'POST',
    body: typeof govde === 'string' ? govde : JSON.stringify(govde),
    ...ek,
    headers: { ...JSON_BASLIK, ...(ek.headers ?? {}) },
  });
}

const cokmeSatirlari = (db) => db.sqlite.prepare('SELECT * FROM cokme ORDER BY id').all();

test('çökme raporu doğrulaması: sürüm, tür ve alan sınırları', () => {
  assert.equal(cokmeDogrula(RAPOR).ilkSatir, 'index out of bounds');
  assert.equal(cokmeDogrula({ ...RAPOR, kind: 'donma' }).tur, 'donma');
  assert.equal(cokmeDogrula({ ...RAPOR, kind: 'baska' }), null);
  assert.equal(cokmeDogrula({ ...RAPOR, version: '1 2' }), null);
  assert.equal(cokmeDogrula({ ...RAPOR, os: 'x'.repeat(101) }), null);
  assert.equal(cokmeDogrula({ ...RAPOR, message: 'x'.repeat(4001) }), null);
  assert.equal(cokmeDogrula({ ...RAPOR, backtrace: 'x'.repeat(16 * 1024 + 1) }), null);
  assert.equal(cokmeDogrula({ ...RAPOR, log_tail: 7 }), null);
  assert.equal(cokmeDogrula([]), null);
  assert.equal(cokmeDogrula({ ...RAPOR, message: '\n\n  ' }).ilkSatir, '(ileti yok)');
});

test('çökme: onay beyanı yoksa ya da geçersizse 400; D1 ve Discord\'a hiçbir şey gitmez', async () => {
  assert.equal(COKME_ONAY, 'cokme-v1');
  const { consent: _, ...onaysiz } = RAPOR;
  assert.equal(cokmeDogrula(onaysiz), null);
  for (const kotu of [false, true, 1, 'cokme-v0', 'evet', null, '']) {
    assert.equal(cokmeDogrula({ ...RAPOR, consent: kotu }), null, String(kotu));
  }
  const env = yerelEnv();
  assert.equal((await handle(cokmePost(onaysiz), env, ARALIK)).status, 400);
  assert.equal((await handle(cokmePost({ ...RAPOR, consent: false }), env, ARALIK)).status, 400);
  assert.equal(cokmeSatirlari(env.DB).length, 0);
});

test('POST /v1/cokme kaydeder, 204 döner; IP ve UA saklanmaz', async () => {
  const env = yerelEnv();
  const r = await handle(cokmePost(RAPOR, { headers: { 'CF-Connecting-IP': '1.2.3.4', 'User-Agent': 'Flowy' } }), env, ARALIK);
  assert.equal(r.status, 204);
  const [satir] = cokmeSatirlari(env.DB);
  assert.equal(satir.surum, '0.2.3');
  assert.equal(satir.tur, 'cokme');
  assert.equal(satir.ilk_satir, 'index out of bounds');
  assert.equal(satir.yigin, RAPOR.backtrace);
  assert.equal(satir.gunluk, RAPOR.log_tail);
  assert.equal(JSON.stringify(satir).includes('1.2.3.4'), false);
  assert.equal(JSON.stringify(satir).includes('Flowy'), false);
});

test('çökme: JSON değilse 415, bozuksa 400, 40 KB üstü 413, kayıt yok', async () => {
  const env = yerelEnv();
  assert.equal((await handle(cokmePost(RAPOR, { headers: { 'Content-Type': 'text/plain' } }), env, ARALIK)).status, 415);
  assert.equal((await handle(cokmePost('{bozuk'), env, ARALIK)).status, 400);
  assert.equal((await handle(cokmePost({ ...RAPOR, kind: 'x' }), env, ARALIK)).status, 400);
  const buyuk = { ...RAPOR, log_tail: 'ş'.repeat(21 * 1024) };
  assert.equal((await handle(cokmePost(buyuk), env, ARALIK)).status, 413);
  // 40 KB'ın altındaki en büyük meşru rapor kabul edilir.
  const sinirda = { ...RAPOR, backtrace: 'a'.repeat(16 * 1024), log_tail: 'b'.repeat(16 * 1024), message: 'c'.repeat(4000) };
  assert.equal((await handle(cokmePost(sinirda), env, ARALIK)).status, 204);
  assert.equal(cokmeSatirlari(env.DB).length, 1);
  assert.equal((await handle(new Request(`${URL_BASE}/v1/cokme`), env, ARALIK)).status, 405);
});

test('çökme günlük bütçesi GUNLUK_COKME ile sınırlıdır; ertesi gün yenilenir', async () => {
  assert.equal(GUNLUK_COKME, 300);
  const env = { ...yerelEnv(), GUNLUK_COKME: '2' };
  for (let i = 0; i < 2; i++) assert.equal((await handle(cokmePost(RAPOR), env, ARALIK)).status, 204);
  const r = await handle(cokmePost(RAPOR), env, ARALIK);
  assert.equal(r.status, 429);
  assert.equal(r.headers.get('Retry-After'), '3600');
  assert.equal(cokmeSatirlari(env.DB).length, 2);
  assert.equal((await handle(cokmePost(RAPOR), env, OCAK)).status, 204);
});

test('çökme hız sınırı geri bildirim bağlamasını kendi anahtarıyla kullanır; aşılınca 429', async () => {
  const anahtarlar = [];
  const env = {
    DB: sahteDb(),
    SINIR_GERI: { limit: async ({ key }) => (anahtarlar.push(key), { success: false }) },
  };
  const r = await handle(cokmePost(RAPOR, { headers: { 'CF-Connecting-IP': '9.9.9.9' } }), env, ARALIK);
  assert.equal(r.status, 429);
  assert.deepEqual(anahtarlar, ['cokme:9.9.9.9']);
  assert.equal(cokmeSatirlari(env.DB).length, 0);
});

test('çökme özeti Discord\'a iletilir: sürüm, tür, ilk satır ve bugünkü sayı; saatlik sınır paylaşılır', async () => {
  const env = { ...discordEnv(), DISCORD_SAATLIK: '3' };
  const gonderilen = [];
  const gonder = async (_u, init) => (gonderilen.push(JSON.parse(init.body)), new Response(null, { status: 204 }));
  await handle(cokmePost(RAPOR), env, ARALIK, gonder);
  await handle(cokmePost({ ...RAPOR, message: 'index out of bounds\nbaşka konum' }), env, ARALIK, gonder);
  const [ilk, ikinci] = gonderilen.map((g) => g.embeds[0]);
  assert.equal(ilk.title, 'Flowy çökme raporu');
  assert.equal(ilk.description, 'index out of bounds');
  const alan = (e, ad) => e.fields.find((f) => f.name === ad).value;
  assert.equal(alan(ilk, 'Sürüm'), '0.2.3');
  assert.equal(alan(ilk, 'Tür'), 'cokme');
  assert.equal(alan(ilk, 'Bugün'), '1');
  assert.equal(alan(ikinci, 'Bugün'), '2');
  assert.deepEqual(gonderilen[0].allowed_mentions, { parse: [] });
  // Yığın ve günlük Discord'a gitmez.
  assert.equal(JSON.stringify(gonderilen).includes('flowy::a'), false);
  // Geri bildirim ve çökme aynı saatlik bütçeyi kullanır.
  await handle(geri({ puan: 3, surum: '1' }), env, ARALIK, gonder);
  await handle(cokmePost({ ...RAPOR, kind: 'donma', message: '@everyone [x](y)' }), env, ARALIK, gonder);
  assert.equal(gonderilen.length, 3);
  assert.equal(cokmeSatirlari(env.DB).length, 3);
  // Webhook yoksa hiçbir şey çağrılmaz.
  const sessiz = yerelEnv();
  let cagri = 0;
  await handle(cokmePost(RAPOR), sessiz, ARALIK, async () => { cagri++; });
  assert.equal(cagri, 0);
});

test('Discord çökme özeti biçimlendirmeden arındırılır', async () => {
  const env = discordEnv();
  const gonderilen = [];
  const gonder = async (_u, init) => (gonderilen.push(JSON.parse(init.body)), new Response(null, { status: 204 }));
  await handle(cokmePost({ ...RAPOR, kind: 'donma', message: '@everyone [x](https://k.example) **b**' }), env, ARALIK, gonder);
  assert.equal(gonderilen[0].embeds[0].title, 'Flowy donma raporu');
  assert.equal(gonderilen[0].embeds[0].description, '\\@everyone \\[x\\]\\(https\\://k.example\\) \\*\\*b\\*\\*');
});

test('cron 14 günden eski çökme raporlarını budar', async () => {
  const env = yerelEnv();
  env.DB.sqlite.exec(`INSERT INTO cokme (surum, os, tur, ilk_satir, ileti, tarih) VALUES
    ('1', 'w', 'cokme', 'a', 'a', '2026-12-16T00:00:00.000Z'), ('1', 'w', 'donma', 'b', 'b', '2026-12-18T00:00:00.000Z')`);
  await temizle(env, ARALIK);
  assert.deepEqual(cokmeSatirlari(env.DB).map((r) => r.ilk_satir), ['b']);
});
const OTURUM_IP = (ip) => ozetIstek(OTURUM, OTURUM_DURUM, OTURUM_ANAHTAR, ip);
const sayaclar = (db, onek) => db.sqlite.prepare("SELECT COUNT(*) AS n FROM butce WHERE anahtar LIKE ?").get(onek + '%').n;

test('MEDIUM 4: dakikalık cron ara dakikalarda D1 taramaz; 15 dk oturum (24 sa mezarlı), 00:00 UTC bütçe budar', async () => {
  const db = sahteDb();
  let sorgu = 0;
  const izliDb = {
    sqlite: db.sqlite,
    prepare(sql) { sorgu += 1; return db.prepare(sql); },
    batch(ifadeler) { return db.batch(ifadeler); },
  };
  const env = yerelEnv(izliDb);
  const simdi = Date.parse('2026-12-31T00:00:00Z');
  // Biri yeni bitmiş (mezar süresi içinde), biri 24 saatten uzun süredir bitmiş iki oturum.
  db.sqlite.prepare(
    'INSERT INTO dinleme_oturumu (id, anahtar, sarki, konum, caliyor, zaman, bitis, okuma, konuk, acilis, gun, gun_yazim) VALUES (?, ?, NULL, 0, 0, ?, ?, 0, ?, ?, ?, 0)',
  ).run('1'.repeat(32), 'a', simdi - 10_000, simdi - 1000, 'b', simdi - 10_000, '2026-12-30');
  db.sqlite.prepare(
    'INSERT INTO dinleme_oturumu (id, anahtar, sarki, konum, caliyor, zaman, bitis, okuma, konuk, acilis, gun, gun_yazim) VALUES (?, ?, NULL, 0, 0, ?, ?, 0, ?, ?, ?, 0)',
  ).run('2'.repeat(32), 'a', simdi - OTURUM_MEZAR_SURESI - 10_000, simdi - OTURUM_MEZAR_SURESI - 1000, 'b', simdi - OTURUM_MEZAR_SURESI - 10_000, '2026-12-29');
  db.sqlite.exec(
    "INSERT INTO butce (anahtar, adet, gun) VALUES ('yeniip:abc:2026-12-30', 1, '2026-12-30'), " +
    "('do_oturum:2026-12-30', 2, '2026-12-30'), ('do_misafir:2026-12-30', 3, '2026-12-30'), " +
    "('yeniip:abc:2026-12-31', 1, '2026-12-31'), ('do_misafir:2026-12-31', 4, '2026-12-31')",
  );
  // Haftalık cron oturumZamanlandi tarafından işlenmez.
  assert.equal(await oturumZamanlandi({ cron: '0 3 * * 1', scheduledTime: simdi }, env), false);
  // Ara dakika (:07): sıfır D1 sorgusu.
  assert.equal(await oturumZamanlandi({ cron: '* * * * *', scheduledTime: Date.parse('2026-12-31T00:07:00Z') }, env), true);
  assert.equal(sorgu, 0);
  // 15. dakika (:15): yalnız dinleme_oturumu indeksli budanır (mezar süresi dolan silinir), butce taranmaz.
  assert.equal(await oturumZamanlandi({ cron: '* * * * *', scheduledTime: Date.parse('2026-12-31T00:15:00Z') }, env), true);
  assert.equal(sorgu, 1);
  assert.deepEqual(
    db.sqlite.prepare('SELECT id FROM dinleme_oturumu').all().map((r) => r.id),
    ['1'.repeat(32)],
  );
  assert.equal(sayaclar(db, 'yeniip:'), 2);
  assert.equal(sayaclar(db, 'do_oturum:'), 1);
  assert.equal(sayaclar(db, 'do_misafir:'), 2);
  // Gün başı (00:00 UTC): dünün yeniip/ipyaz/do_oturum/do_misafir bütçe satırları budanır, bugününki kalır.
  assert.equal(await oturumZamanlandi({ cron: '* * * * *', scheduledTime: simdi }, env), true);
  assert.deepEqual(
    db.sqlite.prepare('SELECT anahtar FROM butce ORDER BY anahtar').all().map((r) => r.anahtar),
    ['do_misafir:2026-12-31', 'yeniip:abc:2026-12-31'],
  );
  const plan = db.sqlite.prepare('EXPLAIN QUERY PLAN DELETE FROM dinleme_oturumu WHERE bitis <= 100').all();
  assert.ok(plan.some((r) => String(r.detail).includes('dinleme_oturumu_bitis')), JSON.stringify(plan));
});

test('MEDIUM 4 & HIGH 1: oturum D1 yazım maliyeti ve küresel DO istek/yazım üst sınırları ücretsiz planın altındadır', async () => {
  assert.ok(MALIYET_YENI >= 9);
  assert.ok(OTURUM_GUNLUK_OTURUM * OTURUM_DO_ISTEK_PAYI + DO_GUNLUK_MISAFIR_BAGLANTI * MISAFIR_DO_ISTEK_PAYI <= DO_GUNLUK_ISTEK_BUTCESI);
  assert.ok(DO_GUNLUK_ISTEK_BUTCESI < 100_000);
  assert.ok(OTURUM_GUNLUK_OTURUM * OTURUM_DO_YAZIM_PAYI + DO_GUNLUK_MISAFIR_BAGLANTI * MISAFIR_DO_YAZIM_PAYI <= DO_GUNLUK_YAZIM_BUTCESI);
  assert.ok(DO_GUNLUK_YAZIM_BUTCESI < 100_000);
  // Oturumlar ve günlük konuk kotası toplam ek D1 yazımlarını sınırlar.
  assert.ok(60_000 + OTURUM_GUNLUK_OTURUM * (MALIYET_YENI + OTURUM_MISAFIR_GUNLUK_ISTEK) +
    DO_GUNLUK_MISAFIR_BAGLANTI <= 100_000);
  const env = yerelEnv();
  const istek = new Request(`${URL_BASE}/v1/oturum/${OTURUM}`, {
    method: 'POST',
    headers: { ...JSON_BASLIK, Authorization: 'Bearer ' + OTURUM_ANAHTAR, 'CF-Connecting-IP': '198.51.100.5' },
    body: JSON.stringify({ konuk: KONUK }),
  });
  assert.equal((await handle(istek, env, ARALIK)).status, 204);
  assert.equal(butceSatiri(env.DB, OTURUM_BUTCE), MALIYET_YENI);
  assert.equal(butceSatiri(env.DB, 'do_oturum:2026-12-31'), 1);
});

test('MEDIUM 2: IP başına günlük yeni oturum sınırı düşük (3-5), küresel DO oturum kotası ~150-200; az sayıda IP kotayı tüketemez', async () => {
  assert.ok(OTURUM_YENI_IP_GUNLUK >= 3 && OTURUM_YENI_IP_GUNLUK <= 5);
  assert.ok(OTURUM_GUNLUK_OTURUM >= 150 && OTURUM_GUNLUK_OTURUM <= 200);
  assert.ok(Math.ceil(OTURUM_GUNLUK_OTURUM / OTURUM_YENI_IP_GUNLUK) >= 30);
  const env = yerelEnv();
  const ac = (n, ip) => handle(new Request(`${URL_BASE}/v1/oturum/${String(n).padStart(32, 'a')}`, {
    method: 'POST',
    headers: { ...JSON_BASLIK, Authorization: 'Bearer ' + OTURUM_ANAHTAR, 'CF-Connecting-IP': ip },
    body: JSON.stringify({ konuk: KONUK }),
  }), env, ARALIK);
  for (let i = 1; i <= OTURUM_YENI_IP_GUNLUK; i++) {
    assert.equal((await ac(i, '203.0.113.10')).status, 204);
  }
  const asim = await ac(OTURUM_YENI_IP_GUNLUK + 1, '203.0.113.10');
  assert.equal(asim.status, 429);
  assert.equal(butceSatiri(env.DB, 'do_oturum:2026-12-31'), OTURUM_YENI_IP_GUNLUK);
  // Başka bir IP küresel kotadan oturum açmaya devam edebilir.
  assert.equal((await ac(99, '203.0.113.11')).status, 204);
  assert.equal(butceSatiri(env.DB, 'do_oturum:2026-12-31'), OTURUM_YENI_IP_GUNLUK + 1);
});

test('katil bağlantısı jetonu sıkı doğrular ve enjeksiyonu reddeder', async () => {
  const ac = (id, ek = '') => handle(new Request(URL_BASE + '/ac?t=katil&id=' + encodeURIComponent(id) + ek), {});
  const sinir = 's2.' + 'a'.repeat(125);
  assert.equal((await ac(sinir)).status, 200);
  assert.equal((await ac(sinir + 'a')).status, 400);
  assert.equal((await ac('s2.')).status, 400);
  assert.equal((await ac('')).status, 400);
  for (const kotu of [
    'abc.def', 's1.abc', 'S2.abc', 's2.a b', 's2.a\nb', 's2.a\n', 's2.aç', 's2.a/b', 's2.a?b', 's2.a#b', 's2.a%41',
    's2."><script>alert(1)</script>', "s2.';location=1;'", 's2.a"b', 's2.<b>', 's2.a\u202eb', 's2.a\0',
  ]) {
    assert.equal((await ac(kotu)).status, 400, kotu);
  }
  assert.equal((await ac('s2.abc', '&x=1')).status, 400);
  assert.equal((await handle(new Request(URL_BASE + '/ac?t=katil&id=s2.abc&id=s2.abd'), {})).status, 400);
  const html = await (await ac('s2.a-b_c.d')).text();
  assert.ok(html.includes('<a href="flowy://katil/s2.a-b_c.d">'));
  assert.ok(!html.includes('<script>alert'));
});
