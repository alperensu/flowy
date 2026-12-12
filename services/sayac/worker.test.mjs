import assert from 'node:assert/strict';
import { readFileSync } from 'node:fs';
import { DatabaseSync } from 'node:sqlite';
import { test } from 'node:test';
import worker, { GUNLUK_GERI_BILDIRIM, ayBul, geriBildirimDogrula, handle, temizle } from './worker.js';

const ID = 'UCabcdefghijklmnopqrstuv';
const URL_BASE = 'https://sayac.test';

// Bellek içi D1 taklidi: gerçek SQLite (node:sqlite) üzerinde schema.sql ile; böylece
// worker'ın asıl SQL'i (UPSERT, günlük sınır) sınanır.
function sahteDb() {
  const db = new DatabaseSync(':memory:');
  db.exec(readFileSync(new URL('./schema.sql', import.meta.url), 'utf8'));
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
              db.prepare(sql).run(...args);
              return { success: true };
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

const adet = (db, id, ay) =>
  db.sqlite.prepare('SELECT adet FROM dinleme WHERE sanatci = ? AND ay = ?').get(id, ay)?.adet;
const satirSayisi = (db) => db.sqlite.prepare('SELECT COUNT(*) AS n FROM dinleme').get().n;

const ARALIK = new Date('2026-12-31T23:59:59Z');
const OCAK = new Date('2027-01-01T00:00:00Z');

const post = (govde, ek = {}) =>
  new Request(`${URL_BASE}/v1/dinleme`, {
    method: 'POST',
    body: typeof govde === 'string' ? govde : JSON.stringify(govde),
    ...ek,
  });

test('ay sunucu saatinden UTC olarak türetilir', () => {
  assert.equal(ayBul(ARALIK), '2026-12');
  assert.equal(ayBul(OCAK), '2027-01');
  assert.equal(ayBul(new Date('2026-06-30T23:59:59-05:00')), '2026-07');
});

test('geçerli dinleme 204 döner ve sayacı atomik upsert ile artırır', async () => {
  const env = { DB: sahteDb() };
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
  const env = { DB: sahteDb() };
  const r = await handle(post({ sanatci: ID, ay: '1999-01' }), env, ARALIK);
  assert.equal(r.status, 204);
  assert.equal(satirSayisi(env.DB), 1);
  assert.equal(adet(env.DB, ID, '2026-12'), 1);
  assert.equal(adet(env.DB, ID, '1999-01'), undefined);
});

test('geçersiz kimlik ve bozuk gövde reddedilir', async () => {
  const env = { DB: sahteDb() };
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
  const env = { DB: sahteDb() };
  const buyuk = JSON.stringify({ sanatci: ID, doldur: 'x'.repeat(1100) });
  assert.equal((await handle(post(buyuk), env, ARALIK)).status, 413);
  // Content-Length yalan söylese de akış sınırı uygulanır.
  const akis = new Request(`${URL_BASE}/v1/dinleme`, {
    method: 'POST',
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
  const env = { DB: sahteDb() };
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
  const env = { DB: sahteDb() };
  const r = await handle(new Request(`${URL_BASE}/v1/sanatci/UCkisa`), env, ARALIK);
  assert.equal(r.status, 400);
  assert.equal(r.headers.get('Cache-Control'), null);
});

test('başka yol 404, başka yöntem 405; CORS başlığı yok', async () => {
  const env = { DB: sahteDb() };
  for (const yol of ['/', '/v1', '/v1/dinleme/x', '/v1/sanatci', '/v1/sanatci/a/b', '/admin']) {
    assert.equal((await handle(new Request(URL_BASE + yol), env, ARALIK)).status, 404, yol);
  }
  const get = await handle(new Request(`${URL_BASE}/v1/dinleme`), env, ARALIK);
  assert.equal(get.status, 405);
  assert.equal(get.headers.get('Allow'), 'POST');
  const del = await handle(new Request(`${URL_BASE}/v1/sanatci/${ID}`, { method: 'POST', body: '{}' }), env, ARALIK);
  assert.equal(del.status, 405);
  assert.equal(del.headers.get('Allow'), 'GET');
  const secenek = await handle(new Request(`${URL_BASE}/v1/dinleme`, { method: 'OPTIONS' }), env, ARALIK);
  assert.equal(secenek.status, 405);
  for (const r of [get, del, secenek, await handle(post({ sanatci: ID }), env, ARALIK)]) {
    assert.equal([...r.headers.keys()].some((k) => k.startsWith('access-control-')), false);
  }
});

test('hız sınırı aşılınca 429; bağlama yoksa sınırsız çalışır', async () => {
  const anahtarlar = [];
  const sinir = {
    async limit({ key }) {
      anahtarlar.push(key);
      return { success: anahtarlar.length <= 2 };
    },
  };
  const env = { DB: sahteDb(), SINIR: sinir };
  const istek = () => post({ sanatci: ID }, { headers: { 'CF-Connecting-IP': '203.0.113.9' } });
  assert.equal((await handle(istek(), env, ARALIK)).status, 204);
  assert.equal((await handle(istek(), env, ARALIK)).status, 204);
  const reddedilen = await handle(istek(), env, ARALIK);
  assert.equal(reddedilen.status, 429);
  assert.equal(adet(env.DB, ID, '2026-12'), 2);
  assert.deepEqual(new Set(anahtarlar), new Set(['yaz:203.0.113.9']));
  // IP veritabanına hiçbir biçimde yazılmaz.
  assert.equal(JSON.stringify(env.DB.sqlite.prepare('SELECT * FROM dinleme').all()).includes('203.0.113.9'), false);

  const sinirsiz = { DB: sahteDb() };
  assert.equal((await handle(post({ sanatci: ID }), sinirsiz, ARALIK)).status, 204);
});

test('veritabanı hatası 500 döner ve ayrıntı sızdırmaz', async () => {
  const env = {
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
  const env = { DB: sahteDb() };
  const r = await worker.fetch(post({ sanatci: ID }), env);
  assert.equal(r.status, 204);
  assert.equal(adet(env.DB, ID, ayBul()), 1);
});

test('sınırlayıcı bağlaması hata verirse kapalı davranır (503), yazılmaz', async () => {
  const env = { DB: sahteDb(), SINIR: { limit: async () => { throw new Error('arıza'); } } };
  const r = await handle(post({ sanatci: ID }), env, ARALIK);
  assert.equal(r.status, 503);
  assert.equal(satirSayisi(env.DB), 0);
  const g = await handle(new Request(`${URL_BASE}/v1/sanatci/${ID}`), env, ARALIK);
  assert.equal(g.status, 503);
});

test('okuma ve yazma ayrı hız kovalarını kullanır', async () => {
  const anahtarlar = [];
  const env = { DB: sahteDb(), SINIR: { limit: async ({ key }) => (anahtarlar.push(key), { success: true }) } };
  await handle(new Request(`${URL_BASE}/v1/sanatci/${ID}`, { headers: { 'CF-Connecting-IP': '1.2.3.4' } }), env, ARALIK);
  await handle(post({ sanatci: ID }, { headers: { 'CF-Connecting-IP': '1.2.3.4' } }), env, ARALIK);
  assert.deepEqual(anahtarlar, ['oku:1.2.3.4', 'yaz:1.2.3.4']);
});

test('sanatçı başına günlük artış sınırı aşılınca sayaç artmaz ama 204 döner', async () => {
  const env = { DB: sahteDb(), GUNLUK_SINIR: '3' };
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

test('cron temizliği 13 aydan eski satırları siler', async () => {
  const env = { DB: sahteDb() };
  env.DB.sqlite.exec(
    `INSERT INTO dinleme (sanatci, ay, adet) VALUES ('${ID}', '2025-01', 5), ('${ID}', '2026-06', 7), ('${ID}', '2026-12', 9)`,
  );
  await temizle(env, ARALIK);
  assert.equal(adet(env.DB, ID, '2025-01'), undefined);
  assert.equal(adet(env.DB, ID, '2026-06'), 7);
  assert.equal(adet(env.DB, ID, '2026-12'), 9);
});

const geri = (govde, ek = {}) =>
  new Request(`${URL_BASE}/v1/geri-bildirim`, {
    method: 'POST',
    body: typeof govde === 'string' ? govde : JSON.stringify(govde),
    ...ek,
  });
const geriSatirlari = (db) => db.sqlite.prepare('SELECT * FROM geri_bildirim').all();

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
  const env = { DB: sahteDb() };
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
  const env = { DB: sahteDb() };
  assert.equal((await handle(geri({ puan: 9, surum: '1' }), env, ARALIK)).status, 400);
  assert.equal((await handle(geri('{bozuk'), env, ARALIK)).status, 400);
  assert.equal((await handle(geri({ puan: 3, surum: '1', metin: 'x'.repeat(13000) }), env, ARALIK)).status, 413);
  assert.equal((await handle(new Request(`${URL_BASE}/v1/geri-bildirim`), env, ARALIK)).status, 405);
  assert.equal(geriSatirlari(env.DB).length, 0);
});

test('geri bildirim kendi hız kovasını ve günlük üst sınırı kullanır', async () => {
  const anahtarlar = [];
  const env = { DB: sahteDb(), SINIR: { limit: async ({ key }) => (anahtarlar.push(key), { success: true }) } };
  await handle(geri({ puan: 5, surum: '1' }, { headers: { 'CF-Connecting-IP': '9.9.9.9' } }), env, ARALIK);
  assert.deepEqual(anahtarlar, ['geri:9.9.9.9']);
  env.DB.sqlite.exec(
    `WITH RECURSIVE n(i) AS (SELECT 1 UNION ALL SELECT i + 1 FROM n WHERE i < ${GUNLUK_GERI_BILDIRIM})
     INSERT INTO geri_bildirim (puan, metin, surum, tarih) SELECT 3, '', '1', '2026-12-31T10:00:00.000Z' FROM n`,
  );
  assert.equal((await handle(geri({ puan: 5, surum: '1' }), env, ARALIK)).status, 429);
});

test('DISCORD_WEBHOOK varsa kısa bir embed iletilir; yoksa hiçbir şey çağrılmaz', async () => {
  const cagrilar = [];
  const fetcher = async (url, init) => (cagrilar.push({ url, init }), new Response(null, { status: 204 }));
  const env = { DB: sahteDb() };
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
  const env = { DB: sahteDb() };
  for (const kotu of ['kisa', 'dQw4w9WgXcQQ', 'dQw4w9WgXc!', '', 42, null, ['dQw4w9WgXcQ']]) {
    const r = await handle(post({ sanatci: ID, sarki: kotu }), env, ARALIK);
    assert.equal(r.status, 400, JSON.stringify(kotu));
  }
  assert.equal(satirSayisi(env.DB), 0);
  assert.equal(sarkiSatiri(env.DB, 'kisa'), undefined);
});

test('şarkı sanatçıyla birlikte artar; şarkısız istek yalnız sanatçıyı artırır', async () => {
  const env = { DB: sahteDb() };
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
  const env = { DB: sahteDb() };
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
  const env = { DB: sahteDb() };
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
  const env = { DB: sahteDb(), GUNLUK_SINIR: '2' };
  for (let i = 0; i < 4; i++) await handle(post({ sanatci: ID, sarki: VIDEO }), env, ARALIK);
  assert.equal(sarkiSatiri(env.DB, VIDEO).toplam, 2);
  assert.equal(adet(env.DB, ID, '2026-12'), 2);
});
