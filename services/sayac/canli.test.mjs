import assert from 'node:assert/strict';
import { readFileSync, readdirSync } from 'node:fs';
import { DatabaseSync } from 'node:sqlite';
import { test } from 'node:test';
import {
  DO_GUNLUK_MISAFIR_BAGLANTI, CANLI_BAGLANTI_IP_HIZ, CANLI_HIZ, CANLI_MESAJ_AZAMI, EKLE_HIZ, DO_GUNLUK_YAZIM_BUTCESI, ISTEK_KAYIT_ADIMI,
  MISAFIR_IP_BAGLANTI_BUTCESI, MISAFIR_IP_ONERI_BUTCESI, MISAFIR_IP_SINIRI, MISAFIR_SINIRI, OTURUM_DO_TEMIZLIK_YAZIM, OTURUM_DO_YAZIM_PAYI,
  OTURUM_GUNLUK_ISTEK, OTURUM_GUNLUK_OTURUM, OTURUM_MISAFIR_GUNLUK_ISTEK, OTURUM_OMUR,
  OTURUM_SAAT_SAPMA, seam,
} from './sabitler.js';
import {
  OturumDO, canliDurumGecerli, canliEkleGecerli, canliKipGecerli, gunBul, handle,
} from './worker.js';

// Canlı katman testleri: Worker yetki kapısı + Durable Object davranışı (Hibernation simülasyonu).
// Gerçek workerd değildir; API adları wrangler 4.112.0 çalışma zamanında (workerd) doğrulanmıştır.

const URL_BASE = 'https://sayac.test';
const HOST = 'c'.repeat(32);
const GUEST = 'e'.repeat(32);
const OTURUM = 'b'.repeat(32);
const VIDEO = 'dQw4w9WgXcQ';
const yetkili = (token) => ({ Authorization: 'Bearer ' + token });

function sahteDb() {
  const db = new DatabaseSync(':memory:');
  for (const ad of readdirSync(new URL('./migrations/', import.meta.url)).sort()) {
    db.exec(readFileSync(new URL(`./migrations/${ad}`, import.meta.url), 'utf8'));
  }
  return {
    sqlite: db,
    prepare(sql) {
      return {
        bind(...args) {
          return {
            async run() {
              const r = db.prepare(sql).run(...args);
              return { success: true, meta: { changes: Number(r.changes) } };
            },
            async first() {
              return db.prepare(sql).get(...args) ?? null;
            },
            async all() {
              return { results: db.prepare(sql).all(...args) };
            },
          };
        },
      };
    },
  };
}

/** WebSocket sunucu ucu taklidi: OPEN(1)/CLOSING(2)/CLOSED(3) durumları, etiketler, ek veri ve kapanış. */
function soket() {
  return {
    __durum: 3,
    get __acik() { return this.__durum === 1; },
    set __acik(v) { this.__durum = v ? 1 : 3; },
    get readyState() { return this.__durum; },
    __tags: [],
    __ek: null,
    giden: [],
    kapanis: null,
    send(m) { this.giden.push(JSON.parse(m)); },
    close(code, reason) { this.__durum = 3; this.kapanis = { code, reason }; },
    serializeAttachment(v) { this.__ek = structuredClone(v); },
    deserializeAttachment() { return this.__ek ? structuredClone(this.__ek) : null; },
  };
}

/** Bir oturumun kalıcı durumu: depolama, soketler, alarm ve ayarlanan otomatik yanıt. Hibernasyonda da kalır. */
function calisma() {
  const depo = new Map();
  const soketler = [];
  const durum = { alarm: null, oto: null, yazimlar: [] };
  const ctx = {
    storage: {
      kv: {
        get: (k) => structuredClone(depo.get(k)),
        put: (k, v) => { durum.yazimlar.push(k); depo.set(k, structuredClone(v)); },
      },
      setAlarm: async (t) => { durum.alarm = t; },
      deleteAll: async () => { depo.clear(); durum.alarm = null; },
    },
    acceptWebSocket(ws, tags = []) { ws.__tags = tags; ws.__durum = 1; soketler.push(ws); },
    getWebSockets(tag) {
      // Gerçek workerd gibi OPEN (1) ve kapanışı tamamlanmamış CLOSING (2) soketleri döndürür.
      return soketler.filter((s) => (s.__durum === 1 || s.__durum === 2) && (tag === undefined || s.__tags.includes(tag)));
    },
    setWebSocketAutoResponse(pair) { durum.oto = pair; },
  };
  return { ctx, depo, soketler, durum };
}

/** Durable Object ad alanı taklidi. Her fetch/mesaj yeni bir örnek kurar (bellek sıfırlanır: hibernasyon). */
function oturumAdAlani(env) {
  const oturumlar = new Map();
  const ns = {
    cagri: 0,
    calisma(kimlik) {
      if (!oturumlar.has(kimlik)) oturumlar.set(kimlik, calisma());
      return oturumlar.get(kimlik);
    },
    idFromName: (ad) => ad,
    get(kimlik) {
      return {
        fetch: async (istek) => {
          ns.cagri += 1;
          return new OturumDO(ns.calisma(kimlik).ctx, env).fetch(istek);
        },
      };
    },
  };
  return ns;
}

function kur() {
  seam.ciftYarat = () => [{ yerel: true }, soket()];
  seam.yukseltmeYaniti = (istemci) => ({ status: 101, istemci });
  seam.baglantiHiz.clear();
  globalThis.WebSocketRequestResponsePair = class {
    constructor(istek, yanit) { this.istek = istek; this.yanit = yanit; }
  };
  const env = { DB: sahteDb(), YEREL_GELISTIRME: '1' };
  env.OTURUM = oturumAdAlani(env);
  return env;
}

const oturumAc = (env, token = HOST, govde = { konuk: GUEST }, id = OTURUM, tarih = new Date(), ek = {}) => handle(new Request(
  `${URL_BASE}/v1/oturum/${id}`,
  { method: 'POST', headers: { 'Content-Type': 'application/json', ...yetkili(token), ...ek }, body: JSON.stringify(govde) },
), env, tarih);

const baglan = (env, token, ek = {}, tarih = new Date(), id = OTURUM) => handle(new Request(
  `${URL_BASE}/v1/oturum/${id}/canli`,
  { headers: { Upgrade: 'websocket', ...(token ? yetkili(token) : {}), ...ek } },
), env, tarih);

const oturum = (env) => env.OTURUM.calisma(OTURUM);
const soketler = (env) => oturum(env).soketler;
const mesajGonder = (env, ws, mesaj) => new OturumDO(oturum(env).ctx, env).webSocketMessage(ws, mesaj);
const durumMesaji = (sarki = VIDEO, konum = 1000, caliyor = true) => JSON.stringify({ tip: 'durum', sarki, konum, caliyor });
const sonGiden = (ws, tip) => ws.giden.filter((m) => m.tip === tip).at(-1);

test('canlı katman: "ping" çerçevesi DO\'da "pong" ile otomatik yanıtlanır (setWebSocketAutoResponse)', () => {
  const env = kur();
  const c = oturum(env);
  new OturumDO(c.ctx, env);
  assert.equal(c.durum.oto instanceof globalThis.WebSocketRequestResponsePair, true);
  assert.equal(c.durum.oto.istek, 'ping');
  assert.equal(c.durum.oto.yanit, 'pong');
});

test('oturum oluşturma: ev sahibi anahtarıyla 204; aynı anahtar+konuk idempotent; farklı konuk/yabancı 403; aynı host=konuk 400; Allow yalnız POST', async () => {
  const env = kur();
  const get = await handle(new Request(`${URL_BASE}/v1/oturum/${OTURUM}`), env, new Date());
  assert.equal(get.status, 405);
  assert.equal(get.headers.get('Allow'), 'POST');
  assert.equal((await oturumAc(env, HOST, { konuk: HOST })).status, 400);
  assert.equal((await oturumAc(env)).status, 204);
  assert.equal((await oturumAc(env)).status, 204);
  assert.equal((await oturumAc(env, HOST, { konuk: 'f'.repeat(32) })).status, 403);
  assert.equal((await oturumAc(env, 'd'.repeat(32))).status, 403);
  assert.equal((await oturumAc(env, null)).status, 401);
  assert.equal((await oturumAc(env, HOST, { konuk: 'kisa' })).status, 400);
  const satir = JSON.stringify(env.DB.sqlite.prepare('SELECT * FROM dinleme_oturumu').all());
  assert.equal(satir.includes(HOST), false);
  assert.equal(satir.includes(GUEST), false);
});

test('WebSocket yetkisi Worker\'da: anahtarsız, yanlış ve yükseltmesiz istekler DO\'ya hiç ulaşmaz', async () => {
  const env = kur();
  await oturumAc(env);
  assert.equal((await baglan(env, null)).status, 401);
  assert.equal((await baglan(env, 'd'.repeat(32))).status, 403);
  const yukseltmesiz = await handle(new Request(`${URL_BASE}/v1/oturum/${OTURUM}/canli`, { headers: yetkili(HOST) }), env, new Date());
  assert.equal(yukseltmesiz.status, 426);
  assert.equal((await handle(new Request(`${URL_BASE}/v1/oturum/${OTURUM}/canli`, { method: 'POST', headers: { Upgrade: 'websocket', ...yetkili(HOST) } }), env, new Date())).status, 405);
  assert.equal(env.OTURUM.cagri, 0);
  assert.equal((await baglan(env, GUEST)).status, 101);
  assert.equal(env.OTURUM.cagri, 1);
});

test('oturum kimliği bilinmiyorsa 404; süresi dolmuş satır DO\'ya gitmez', async () => {
  const env = kur();
  assert.equal((await baglan(env, GUEST)).status, 404);
  await oturumAc(env);
  env.DB.sqlite.prepare('UPDATE dinleme_oturumu SET bitis = 1').run();
  assert.equal((await baglan(env, GUEST)).status, 404);
  assert.equal(env.OTURUM.cagri, 0);
});

test('ev sahibi durum yayınlar, misafir alır; misafir ping yok sayılır, diğer çerçeve 1008 ile kapatır ve ev sahibi bütçesine dokunmaz', async () => {
  const env = kur();
  await oturumAc(env);
  await baglan(env, HOST);
  await baglan(env, GUEST);
  const [ev, misafir] = soketler(env);
  assert.equal(sonGiden(misafir, 'hos_geldin').rol, 'misafir');
  await mesajGonder(env, ev, durumMesaji(VIDEO, 1500, true));
  const yayin = sonGiden(misafir, 'durum');
  assert.equal(yayin.sarki, VIDEO);
  assert.equal(yayin.konum, 1500);
  assert.equal(yayin.caliyor, true);
  assert.equal(typeof yayin.zaman, 'number');
  const evSayacOnce = ev.deserializeAttachment().istek.adet;
  await mesajGonder(env, misafir, 'ping');
  assert.equal(misafir.kapanis, null);
  assert.equal(ev.deserializeAttachment().istek.adet, evSayacOnce);
  await mesajGonder(env, misafir, durumMesaji('aaaaaaaaaaa', 9, false));
  assert.deepEqual(misafir.kapanis, { code: 1008, reason: 'yetkisiz' });
  assert.equal(ev.kapanis, null);
  assert.equal(ev.deserializeAttachment().istek.adet, evSayacOnce);
  assert.equal(oturum(env).depo.get('durum').sarki, VIDEO);
});

test('biçim denetimi: yanlış kimlik, aralık dışı konum ve fazla alan hata döndürür; boyut aşımı 1009 ile kapatır', async () => {
  const env = kur();
  await oturumAc(env);
  await baglan(env, HOST);
  const [ev] = soketler(env);
  await mesajGonder(env, ev, JSON.stringify({ tip: 'durum', sarki: 'kisa', konum: 1, caliyor: true }));
  await mesajGonder(env, ev, JSON.stringify({ tip: 'durum', sarki: VIDEO, konum: -1, caliyor: true }));
  await mesajGonder(env, ev, JSON.stringify({ tip: 'durum', sarki: VIDEO, konum: 1, caliyor: true, ekstra: 1 }));
  await mesajGonder(env, ev, '{bozuk');
  assert.equal(ev.giden.filter((m) => m.tip === 'hata' && m.kod === 'biçim').length, 4);
  assert.equal(oturum(env).depo.get('durum'), undefined);
  await mesajGonder(env, ev, 'x'.repeat(CANLI_MESAJ_AZAMI + 1));
  assert.deepEqual(ev.kapanis, { code: 1009, reason: 'boyut' });
});

test('ev sahibi hız sınırı: dakikada en çok 30 çerçeve; 31. çerçeve 1008 ile kapatır', async () => {
  const env = kur();
  await oturumAc(env);
  await baglan(env, HOST);
  const [ev] = soketler(env);
  for (let i = 0; i < CANLI_HIZ; i++) await mesajGonder(env, ev, durumMesaji());
  assert.equal(ev.kapanis, null);
  await mesajGonder(env, ev, durumMesaji());
  assert.deepEqual(ev.kapanis, { code: 1008, reason: 'hız' });
});

test('bir dakikada ev sahibi ve 20 misafir kabul edilir; 21. misafir 503, 31. konuk 429 alır; konuk akını ev sahibini engellemez', async () => {
  const env = kur();
  const config = readFileSync(new URL('./wrangler.jsonc', import.meta.url), 'utf8');
  const { ratelimits } = JSON.parse(config.replace(/^\s*\/\/.*$/gm, ''));
  const { limit, period } = ratelimits.find((rule) => rule.name === 'SINIR_OTURUM_KIMLIK').simple;
  assert.equal(period, 60);
  const sayac = new Map();
  env.SINIR_OTURUM_KIMLIK = {
    async limit({ key }) {
      assert.ok(key === `oturumKimlik:${OTURUM}:host` || key === `oturumKimlik:${OTURUM}:misafir`, key);
      const n = (sayac.get(key) ?? 0) + 1;
      sayac.set(key, n);
      return { success: n <= limit };
    },
  };
  await oturumAc(env);
  assert.equal((await baglan(env, HOST, { 'CF-Connecting-IP': '203.0.113.1' })).status, 101);
  for (let i = 0; i < MISAFIR_SINIRI; i++) {
    assert.equal((await baglan(env, GUEST, { 'CF-Connecting-IP': `198.51.100.${i + 1}` })).status, 101);
  }
  assert.equal((await baglan(env, GUEST, { 'CF-Connecting-IP': '198.51.100.201' })).status, 503);
  assert.equal(soketler(env).filter((s) => s.__tags.includes('misafir')).length, MISAFIR_SINIRI);
  for (let i = MISAFIR_SINIRI + 1; i < limit; i++) {
    assert.equal((await baglan(env, GUEST, { 'CF-Connecting-IP': `198.51.100.${i + 1}` })).status, 503);
  }
  assert.equal((await baglan(env, GUEST, { 'CF-Connecting-IP': '198.51.100.250' })).status, 429);
  // Konuk kovası dolmuş olsa da ev sahibi ayrı kova kullandığından yeniden bağlanabilir.
  assert.equal((await baglan(env, HOST, { 'CF-Connecting-IP': '203.0.113.1' })).status, 101);
});

test('yeni ev sahibi eskisini değiştirir: eski soket 4001 ile kapanır, yalnız yeni ev sahibi açık kalır', async () => {
  const env = kur();
  await oturumAc(env);
  await baglan(env, HOST);
  await baglan(env, HOST);
  const [eski, yeni] = soketler(env);
  assert.deepEqual(eski.kapanis, { code: 4001, reason: 'yenilendi' });
  assert.equal(yeni.__acik, true);
  assert.equal(oturum(env).ctx.getWebSockets('host').length, 1);
});

test('ev sahibi ayrılınca misafirlere ev_kapandi gider; ayrılan misafire kendi ayrılışı gönderilmez', async () => {
  const env = kur();
  await oturumAc(env);
  await baglan(env, HOST);
  await baglan(env, GUEST);
  const [ev, misafir] = soketler(env);
  ev.__acik = false;
  await new OturumDO(oturum(env).ctx, env).webSocketClose(ev);
  assert.equal(sonGiden(misafir, 'ev').kod, 'ev_kapandi');
  misafir.__acik = false;
  const onceki = misafir.giden.length;
  await new OturumDO(oturum(env).ctx, env).webSocketClose(misafir);
  assert.equal(misafir.giden.length, onceki);
});

test('hibernasyon: yeni misafir son yayını soket ekinden alır; durum SQLite yazımları sınırlıdır', async () => {
  const env = kur();
  await oturumAc(env);
  await baglan(env, HOST);
  const [ev] = soketler(env);
  await mesajGonder(env, ev, durumMesaji(VIDEO, 5000, true));
  assert.equal(oturum(env).depo.get('durum').konum, 5000);
  // Duraklatma hemen yayılır; SQLite'a bir dakika dolmadan yazılmaz.
  await mesajGonder(env, ev, durumMesaji(VIDEO, 9000, false));
  assert.equal(oturum(env).depo.get('durum').konum, 5000);
  await baglan(env, GUEST);
  const misafir = soketler(env).at(-1);
  assert.equal(sonGiden(misafir, 'hos_geldin').durum.konum, 9000);
  assert.equal(sonGiden(misafir, 'hos_geldin').durum.caliyor, false);
  assert.equal(sonGiden(misafir, 'hos_geldin').durum.sarki, VIDEO);
});

test('süre: bitiş geçmişse DO 410 döner; alarm tüm soketleri 4003 ile kapatır ve veriyi siler', async () => {
  const env = kur();
  await oturumAc(env);
  const gecmis = await new OturumDO(oturum(env).ctx, env).fetch(new Request('https://oturum.iç/canli', {
    headers: { 'X-Rol': 'host', 'X-Bitis': String(Date.now() - 1) },
  }));
  assert.equal(gecmis.status, 410);
  await baglan(env, HOST);
  await baglan(env, GUEST);
  const satir = env.DB.sqlite.prepare('SELECT bitis FROM dinleme_oturumu').get();
  assert.equal(oturum(env).durum.alarm, satir.bitis);
  assert.equal(satir.bitis - Date.now() <= OTURUM_OMUR, true);
  await new OturumDO(oturum(env).ctx, env).alarm();
  assert.ok(soketler(env).every((s) => s.kapanis?.code === 4003));
  assert.equal(oturum(env).depo.size, 0);
});

test('geçersiz rol ya da X-Bitis başlığı DO tarafından reddedilir', async () => {
  const env = kur();
  const dogru = await new OturumDO(oturum(env).ctx, env).fetch(new Request('https://oturum.iç/canli', {
    headers: { 'X-Rol': 'yönetici', 'X-Bitis': String(Date.now() + 60000) },
  }));
  assert.equal(dogru.status, 400);
});

test('canliDurumGecerli: yalnız tam dört alan ve doğru türler geçer', () => {
  const iyi = { tip: 'durum', sarki: VIDEO, konum: 0, caliyor: false };
  assert.equal(canliDurumGecerli(iyi), true);
  assert.equal(canliDurumGecerli({ ...iyi, konum: 1.5 }), false);
  assert.equal(canliDurumGecerli({ ...iyi, caliyor: 1 }), false);
  assert.equal(canliDurumGecerli({ ...iyi, tip: 'nabiz' }), false);
  assert.equal(canliDurumGecerli(null), false);
  assert.equal(canliDurumGecerli([]), false);
});

test('günlük ev sahibi DO bütçesi dolunca 429 ve 4029 kapanır; sonraki denemeler DO\'ya ulaşmadan Worker\'da 429 alır', async () => {
  const env = kur();
  await oturumAc(env);
  await baglan(env, HOST);
  await baglan(env, GUEST);
  oturum(env).depo.set('istek', { gun: gunBul(new Date()), adet: OTURUM_GUNLUK_ISTEK });
  const r = await baglan(env, HOST);
  assert.equal(r.status, 429);
  assert.equal(r.headers.get('X-Butce-Bitti'), null);
  assert.ok(soketler(env).every((s) => s.kapanis?.code === 4029));
  const cagriOnce = env.OTURUM.cagri;
  assert.equal((await baglan(env, HOST)).status, 429);
  assert.equal((await baglan(env, GUEST)).status, 429);
  assert.equal(env.OTURUM.cagri, cagriOnce);
});

test('bütçe dolu bir oturumda ev sahibi mesajı soketi 4029 ile kapatır', async () => {
  const env = kur();
  await oturumAc(env);
  await baglan(env, HOST);
  const [ev] = soketler(env);
  oturum(env).depo.set('istek', { gun: gunBul(new Date()), adet: OTURUM_GUNLUK_ISTEK });
  await mesajGonder(env, ev, durumMesaji());
  assert.deepEqual(ev.kapanis, { code: 4029, reason: 'günlük kota' });
});

test('istek sayacı oturum ömrü boyunca kalır (gece yarısında sıfırlanmaz) ve her uyanmada tam sayıyı korur', async () => {
  const env = kur();
  await oturumAc(env);
  await baglan(env, HOST);
  await baglan(env, GUEST);
  const [ev, misafir] = soketler(env);
  const c = oturum(env);
  assert.deepEqual(c.depo.get('istek'), { ust: ISTEK_KAYIT_ADIMI });
  assert.equal(ev.deserializeAttachment().istek.adet, 1);
  await mesajGonder(env, ev, durumMesaji());
  assert.equal(ev.deserializeAttachment().istek.adet, 2);
  for (let adet = 2; adet < OTURUM_GUNLUK_ISTEK; ++adet) {
    assert.equal(new OturumDO(c.ctx, env).istekHarca('host'), true);
  }
  assert.equal(ev.deserializeAttachment().istek.adet, OTURUM_GUNLUK_ISTEK);
  assert.equal(misafir.deserializeAttachment().istek.adet, OTURUM_GUNLUK_ISTEK);
  assert.equal((await baglan(env, HOST)).status, 429);
  assert.equal(c.durum.yazimlar.filter((key) => key === 'istek').length,
    OTURUM_GUNLUK_ISTEK / ISTEK_KAYIT_ADIMI);
  // Eski günlü kayıt olsa bile oturum-ömrü sayacı sıfırlanmaz.
  c.depo.set('istek', { gun: '1999-01-01', adet: OTURUM_GUNLUK_ISTEK });
  assert.equal(new OturumDO(c.ctx, env).istekHarca('host'), false);
});

test('açık soket kalmadan örnek kaybolursa ayrılan istekler yeniden harcanamaz', async () => {
  const env = kur();
  await oturumAc(env);
  await baglan(env, HOST);
  const [ev] = soketler(env);
  ev.close(1000, '');
  await baglan(env, HOST);
  assert.equal(soketler(env).at(-1).deserializeAttachment().istek.adet, ISTEK_KAYIT_ADIMI + 1);
});

test('HIGH 1: küresel günlük DO oturum sınırı yeni oturumu ve gün devri yükseltmesini DO\'ya gitmeden 503 ile keser', async () => {
  const env = { ...kur(), OTURUM_GUNLUK_OTURUM: '2' };
  const bugun = new Date('2026-12-31T22:00:00Z');
  const yarin = new Date('2027-01-01T00:10:00Z');
  assert.equal((await oturumAc(env, HOST, { konuk: GUEST }, '1'.repeat(32), bugun)).status, 204);
  assert.equal((await oturumAc(env, HOST, { konuk: GUEST }, '2'.repeat(32), bugun)).status, 204);
  const ucu = await oturumAc(env, HOST, { konuk: GUEST }, '3'.repeat(32), bugun);
  assert.equal(ucu.status, 503);
  assert.deepEqual(await ucu.json(), { hata: 'kapasite' });
  // Yeni UTC gününde 2 oturum kotasını doldur; dünkü oturumun gün devri bağlantısı DO'ya ulaşmadan 503 alır.
  assert.equal((await oturumAc(env, HOST, { konuk: GUEST }, '4'.repeat(32), yarin)).status, 204);
  assert.equal((await oturumAc(env, HOST, { konuk: GUEST }, '5'.repeat(32), yarin)).status, 204);
  const devir = await baglan(env, HOST, {}, yarin, '1'.repeat(32));
  assert.equal(devir.status, 503);
  assert.equal(env.OTURUM.cagri, 0);
});

test('HIGH 2: konuk bütçesi dolunca yalnız yeni konuklar 429 alır; ev sahibi kopmaz ve yayın sürer', async () => {
  const env = kur();
  await oturumAc(env);
  await baglan(env, HOST, { 'CF-Connecting-IP': '203.0.113.10' });
  const [ev] = soketler(env);
  env.DB.sqlite.prepare('UPDATE dinleme_oturumu SET misafir_baglanti = ?').run(
    JSON.stringify({ adet: OTURUM_MISAFIR_GUNLUK_ISTEK }),
  );
  const r1 = await baglan(env, GUEST, { 'CF-Connecting-IP': '198.51.100.10' });
  assert.equal(r1.status, 429);
  assert.equal(ev.kapanis, null);
  assert.equal(ev.readyState, 1);
  // İkinci konuk denemesi D1 kotasından DO'ya ulaşmadan 429 döner.
  const cagriOnce = env.OTURUM.cagri;
  assert.equal((await baglan(env, GUEST, { 'CF-Connecting-IP': '198.51.100.11' })).status, 429);
  assert.equal(env.OTURUM.cagri, cagriOnce);
  // Ev sahibi durum göndermeye ve yeniden bağlanmaya devam edebilir.
  await mesajGonder(env, ev, durumMesaji(VIDEO, 2000, true));
  assert.equal(oturum(env).depo.get('durum').konum, 2000);
  assert.equal((await baglan(env, HOST, { 'CF-Connecting-IP': '203.0.113.10' })).status, 101);
});

test('HIGH 2: tek IP en çok MISAFIR_IP_SINIRI konuk açabilir; oturumu kilitlemez ve başka IP bağlanabilir', async () => {
  const env = kur();
  await oturumAc(env);
  await baglan(env, HOST, { 'CF-Connecting-IP': '203.0.113.1' });
  for (let i = 0; i < MISAFIR_IP_SINIRI; i++) {
    assert.equal((await baglan(env, GUEST, { 'CF-Connecting-IP': '198.51.100.99' })).status, 101);
  }
  assert.equal((await baglan(env, GUEST, { 'CF-Connecting-IP': '198.51.100.99' })).status, 429);
  // Başka IP'li meşru konuk etkilenmez (oturum bütçesi zehirlenmez).
  assert.equal((await baglan(env, GUEST, { 'CF-Connecting-IP': '198.51.100.100' })).status, 101);
});

test('MEDIUM 3: ev sahibi hız penceresi yeniden bağlanmada ve kapanıp uyanmada korunur', async () => {
  const env = kur();
  await oturumAc(env);
  await baglan(env, HOST, { 'CF-Connecting-IP': '203.0.113.5' });
  const [ev1] = soketler(env);
  for (let i = 0; i < CANLI_HIZ; i++) await mesajGonder(env, ev1, durumMesaji());
  // Kapanıp hibernasyondan sonra yeniden bağlansa bile 31. mesaj 1008 ile kesilir.
  await new OturumDO(oturum(env).ctx, env).webSocketClose(ev1, 1000, '');
  assert.equal((await baglan(env, HOST, { 'CF-Connecting-IP': '203.0.113.5' })).status, 101);
  const ev2 = soketler(env).at(-1);
  await mesajGonder(env, ev2, durumMesaji());
  assert.deepEqual(ev2.kapanis, { code: 1008, reason: 'hız' });
  // 1008 sonrası yeniden bağlanınca pencere hâlâ doludur.
  assert.equal((await baglan(env, HOST, { 'CF-Connecting-IP': '203.0.113.5' })).status, 101);
  const ev3 = soketler(env).at(-1);
  await mesajGonder(env, ev3, durumMesaji());
  assert.deepEqual(ev3.kapanis, { code: 1008, reason: 'hız' });
});

test('MEDIUM 3: IP+oturum başına yeniden bağlanma hızı hem Worker\'da hem DO\'da sınırlar', async () => {
  const env = kur();
  await oturumAc(env);
  const ip = { 'CF-Connecting-IP': '203.0.113.7' };
  for (let i = 0; i < CANLI_BAGLANTI_IP_HIZ; i++) {
    assert.equal((await baglan(env, HOST, ip)).status, 101);
  }
  const cagriOnce = env.OTURUM.cagri;
  // Worker izolesi 7. denemeyi DO'ya göndermeden 429 ile reddeder.
  assert.equal((await baglan(env, HOST, ip)).status, 429);
  assert.equal(env.OTURUM.cagri, cagriOnce);
  // Farklı izoleye düşse bile (Worker haritası boşken) DO kendi sayacından 429 döner.
  seam.baglantiHiz.clear();
  assert.equal((await baglan(env, HOST, ip)).status, 429);
  assert.equal(env.OTURUM.cagri, cagriOnce + 1);
});

test('MEDIUM 5: yayında bozuk misafir soketi düşürülür, kalan misafirler durum ve ev_kapandi alır', async () => {
  const env = kur();
  await oturumAc(env);
  await baglan(env, HOST, { 'CF-Connecting-IP': '203.0.113.1' });
  await baglan(env, GUEST, { 'CF-Connecting-IP': '198.51.100.1' });
  await baglan(env, GUEST, { 'CF-Connecting-IP': '198.51.100.2' });
  await baglan(env, GUEST, { 'CF-Connecting-IP': '198.51.100.3' });
  const [ev, bozuk, kapanan, saglam] = soketler(env);
  bozuk.send = () => { throw new Error('kopuk soket'); };
  kapanan.__durum = 2; // CLOSING
  await mesajGonder(env, ev, durumMesaji(VIDEO, 3333, true));
  assert.equal(bozuk.kapanis?.code, 1011);
  assert.equal(kapanan.kapanis?.code, 1011);
  assert.equal(sonGiden(saglam, 'durum').konum, 3333);
  // İkinci bir bozuk soketle ev_kapandi yayını da sağlam misafire ulaşır.
  await baglan(env, GUEST, { 'CF-Connecting-IP': '198.51.100.4' });
  const bozuk2 = soketler(env).at(-1);
  bozuk2.send = () => { throw new Error('kopuk2'); };
  await new OturumDO(oturum(env).ctx, env).webSocketClose(ev, 1000, 'kapandı');
  assert.equal(bozuk2.kapanis?.code, 1011);
  assert.equal(sonGiden(saglam, 'ev').kod, 'ev_kapandi');
});

test('P2 doğruluk: webSocketClose her dalda ws.close() çağırır ve CLOSING soketi misafir kapasitesinden düşer', async () => {
  const env = kur();
  await oturumAc(env);
  await baglan(env, HOST, { 'CF-Connecting-IP': '203.0.113.1' });
  for (let i = 0; i < MISAFIR_SINIRI; i++) {
    assert.equal((await baglan(env, GUEST, { 'CF-Connecting-IP': `198.51.100.${i + 1}` })).status, 101);
  }
  const misafir1 = soketler(env)[1];
  // İstemci kapanış başlattı (CLOSING = 2): webSocketClose el sıkışmasını tamamlamalı.
  misafir1.__durum = 2;
  await new OturumDO(oturum(env).ctx, env).webSocketClose(misafir1, 1000, 'ayrıldı', true);
  assert.deepEqual(misafir1.kapanis, { code: 1000, reason: 'ayrıldı' });
  assert.equal(misafir1.readyState, 3);
  // Yer açıldığı için yeni misafir kabul edilir.
  assert.equal((await baglan(env, GUEST, { 'CF-Connecting-IP': '198.51.100.200' })).status, 101);
  // Gönderilemez kapanış kodu (1006) 1000'e indirgenerek ev sahibinde de ws.close() çağrılır.
  const ev = soketler(env)[0];
  ev.__durum = 2;
  await new OturumDO(oturum(env).ctx, env).webSocketClose(ev, 1006, '', false);
  assert.deepEqual(ev.kapanis, { code: 1000, reason: '' });
  assert.equal(ev.readyState, 3);
});

test('LOW 8: Origin başlığı 403 ile DO\'ya gitmeden reddedilir; fazla X-Bitis 400; çok baytlı UTF-8 1009 ile kapanır', async () => {
  const env = kur();
  await oturumAc(env);
  const originli = await baglan(env, HOST, { Origin: 'https://kotu.example' });
  assert.equal(originli.status, 403);
  assert.equal(env.OTURUM.cagri, 0);
  const asiriBitis = await new OturumDO(oturum(env).ctx, env).fetch(new Request('https://oturum.iç/canli', {
    headers: { 'X-Rol': 'host', 'X-Bitis': String(Date.now() + OTURUM_OMUR + OTURUM_SAAT_SAPMA + 1_000) },
  }));
  assert.equal(asiriBitis.status, 400);
  await baglan(env, HOST);
  const [ev] = soketler(env);
  // 200 adet 'ş' = 200 UTF-16 birimi ama 400 UTF-8 baytı (> 384).
  await mesajGonder(env, ev, 'ş'.repeat(200));
  assert.deepEqual(ev.kapanis, { code: 1009, reason: 'boyut' });
});

test('HIGH 1: fetch KV yazımı yapmaz; 1 mesaj + 5 bağlan/kapat saldırısı istek başına en çok 1 SQLite yazımı yapar ve yeniden bağlanma sınırı hibernasyonda korunur', async () => {
  const env = kur();
  const oncekiSimdi = seam.simdi;
  let saat = Date.parse('2026-12-31T12:00:00Z');
  seam.simdi = () => saat;
  try {
    await oturumAc(env, HOST, { konuk: GUEST }, OTURUM, new Date(saat));
    const ip = { 'CF-Connecting-IP': '203.0.113.42' };
    // İlk bağlantıda fetch() 'baglanti' veya 'sinir' KV yazımı yapmaz (yalnız istek + bitis).
    assert.equal((await baglan(env, HOST, ip, new Date(saat))).status, 101);
    const c = oturum(env);
    assert.equal(c.durum.yazimlar.filter((k) => k === 'baglanti' || k === 'sinir' || k === 'hiz').length, 0);
    // 1 durum mesajı -> 1 'durum' yazımı; ev sahibi kapanınca son soket olduğu için 1 birleşik 'sinir' yazımı.
    const ev1 = soketler(env).at(-1);
    await mesajGonder(env, ev1, durumMesaji(VIDEO, 1000, true));
    await new OturumDO(c.ctx, env).webSocketClose(ev1, 1000, '');
    assert.equal(c.durum.yazimlar.filter((k) => k === 'durum').length, 1);
    assert.equal(c.durum.yazimlar.filter((k) => k === 'sinir').length, 1);
    // Aynı dakika içinde 5 bağlan+kapat (toplam 6 bağlantı = CANLI_BAGLANTI_IP_HIZ): her döngü en çok 1 'sinir' yazımı.
    for (let i = 1; i < CANLI_BAGLANTI_IP_HIZ; i++) {
      saat += 1000;
      assert.equal((await baglan(env, HOST, ip, new Date(saat))).status, 101);
      const ev = soketler(env).at(-1);
      await new OturumDO(c.ctx, env).webSocketClose(ev, 1000, '');
    }
    // 7 istek (6 fetch + 1 mesaj) karşılığı durum+sinir toplamı 7 (eski 13 yerine); 'baglanti'/'hiz' anahtarı hiç yazılmaz.
    const durumVeSinir = c.durum.yazimlar.filter((k) => k === 'durum' || k === 'sinir').length;
    assert.equal(durumVeSinir, CANLI_BAGLANTI_IP_HIZ + 1);
    assert.equal(c.durum.yazimlar.filter((k) => k === 'baglanti' || k === 'hiz').length, 0);
    // Tüm soketler kapalı (tam hibernasyon) ve Worker haritası temiz olsa bile 7. bağlantı DO'da 429 alır ve 'sinir' yazmaz.
    const sinirOnce429 = c.durum.yazimlar.filter((k) => k === 'sinir').length;
    seam.baglantiHiz.clear();
    assert.equal((await baglan(env, HOST, ip, new Date(saat + 1000))).status, 429);
    assert.equal(c.durum.yazimlar.filter((k) => k === 'sinir').length, sinirOnce429);
    // Yeni dakikada bir misafir açıkken ev sahibi bağlanıp kapatırsa 'sinir' KV'ye hiç yazılmaz (açık soket ekine aktarılır).
    saat += 65_000;
    assert.equal((await baglan(env, GUEST, { 'CF-Connecting-IP': '198.51.100.55' }, new Date(saat))).status, 101);
    const sinirOnce = c.durum.yazimlar.filter((k) => k === 'sinir').length;
    assert.equal((await baglan(env, HOST, ip, new Date(saat + 1000))).status, 101);
    const evSon = soketler(env).at(-1);
    await new OturumDO(c.ctx, env).webSocketClose(evSon, 1000, '');
    assert.equal(c.durum.yazimlar.filter((k) => k === 'sinir').length, sinirOnce);
    // Değişmeyen hız/bağlantı penceresiyle tekrar kapanış fazladan 'sinir' yazımı yapmaz.
    const misafir = soketler(env).find((s) => s.__tags.includes('misafir') && s.readyState === 1);
    await new OturumDO(c.ctx, env).webSocketClose(misafir, 1000, '');
    const sonSinir = c.durum.yazimlar.filter((k) => k === 'sinir').length;
    await new OturumDO(c.ctx, env).webSocketClose(misafir, 1000, '');
    assert.equal(c.durum.yazimlar.filter((k) => k === 'sinir').length, sonSinir);
    // Tüm yazılan KV anahtarları bütçelenen 6 anahtar (+ 1 alarm = OTURUM_DO_TEMIZLIK_YAZIM) içinde kalır.
    const bilinenAnahtarlar = new Set(['bitis', 'durum', 'istek', 'misafir_istek', 'sinir', 'ortak']);
    assert.ok(c.durum.yazimlar.every((k) => bilinenAnahtarlar.has(k)));
    assert.equal(bilinenAnahtarlar.size + 1, OTURUM_DO_TEMIZLIK_YAZIM);
    assert.ok(OTURUM_GUNLUK_OTURUM * OTURUM_DO_YAZIM_PAYI <= DO_GUNLUK_YAZIM_BUTCESI);
  } finally {
    seam.simdi = oncekiSimdi;
  }
});

test('HIGH 1: UTC gece yarısı devrinde açık soketler yeni gün kotası olmadan yazamaz (1000 gün devri, 0 KV yazımı) ve sayaç sıfırlanmaz', async () => {
  const env = { ...kur(), OTURUM_GUNLUK_OTURUM: '1' };
  const oncekiSimdi = seam.simdi;
  let saat = Date.parse('2026-12-31T23:55:00Z');
  seam.simdi = () => saat;
  try {
    const id1 = '1'.repeat(32);
    const id2 = '2'.repeat(32);
    assert.equal((await oturumAc(env, HOST, { konuk: GUEST }, id1, new Date(saat))).status, 204);
    assert.equal((await baglan(env, HOST, { 'CF-Connecting-IP': '203.0.113.1' }, new Date(saat), id1)).status, 101);
    assert.equal((await baglan(env, GUEST, { 'CF-Connecting-IP': '198.51.100.1' }, new Date(saat), id1)).status, 101);
    const c1 = env.OTURUM.calisma(id1);
    const [ev, misafir] = c1.soketler;
    await new OturumDO(c1.ctx, env).webSocketMessage(ev, durumMesaji(VIDEO, 1000, true));
    assert.equal(ev.deserializeAttachment().istek.adet, 2);

    // 2. güne geç ve 2. günün küresel do_oturum kotasını (1) yeni bir oturumla doldur.
    saat = Date.parse('2027-01-01T00:05:00Z');
    assert.equal((await oturumAc(env, HOST, { konuk: GUEST }, id2, new Date(saat))).status, 204);
    const yazimOnce = c1.durum.yazimlar.length;

    // 1. günden açık kalan ev sahibi mesaj gönderince 1000 gün devri ile kapanır ve 0 SQLite yazımı yapar.
    await new OturumDO(c1.ctx, env).webSocketMessage(ev, durumMesaji(VIDEO, 2000, true));
    assert.deepEqual(ev.kapanis, { code: 1000, reason: 'gün devri' });
    // Açık kalan 1. gün soketlerinin kapanışı da 2. günde 0 SQLite yazımı yapar.
    await new OturumDO(c1.ctx, env).webSocketClose(ev, 1000, 'gün devri');
    await new OturumDO(c1.ctx, env).webSocketClose(misafir, 1000, '');
    assert.equal(c1.durum.yazimlar.length, yazimOnce);

    // 2. gün do_oturum dolu olduğundan yeniden bağlanma DO'ya gitmeden 503 alır.
    const cagriOnce = env.OTURUM.cagri;
    assert.equal((await baglan(env, HOST, { 'CF-Connecting-IP': '203.0.113.1' }, new Date(saat), id1)).status, 503);
    assert.equal(env.OTURUM.cagri, cagriOnce);

    // Eski X-Gun doğrudan DO'ya gelirse 503 (0 yazım), gelecekteki X-Gun 400 (0 yazım) döner.
    const eskiGun = await new OturumDO(c1.ctx, env).fetch(new Request('https://oturum.iç/canli', {
      headers: { 'X-Rol': 'host', 'X-Bitis': String(saat + 60_000), 'X-Gun': '2026-12-31' },
    }));
    assert.equal(eskiGun.status, 503);
    const ileriGun = await new OturumDO(c1.ctx, env).fetch(new Request('https://oturum.iç/canli', {
      headers: { 'X-Rol': 'host', 'X-Bitis': String(saat + 60_000), 'X-Gun': '2027-01-05' },
    }));
    assert.equal(ileriGun.status, 400);
    assert.equal(c1.durum.yazimlar.length, yazimOnce);

    // 2. gün kapasitesi artırıldığında yeniden bağlanma 2. gün kotasını harcar ama oturum istek sayacını sıfırlamaz.
    env.OTURUM_GUNLUK_OTURUM = '2';
    const yeniBag = await baglan(env, HOST, { 'CF-Connecting-IP': '203.0.113.1' }, new Date(saat), id1);
    assert.equal(yeniBag.status, 101);
    const yeniEv = c1.soketler.at(-1);
    assert.equal(yeniEv.deserializeAttachment().gun, '2027-01-01');
    assert.equal(yeniEv.deserializeAttachment().istek.adet, ISTEK_KAYIT_ADIMI + 1);
    assert.equal(
      env.DB.sqlite.prepare("SELECT adet FROM butce WHERE anahtar = 'do_oturum:2027-01-01'").get().adet,
      2,
    );
  } finally {
    seam.simdi = oncekiSimdi;
  }
});

test('LOW 3: X-Bitis küçük saat sapmasını (OTURUM_SAAT_SAPMA) kabul eder, üstünü ve geçersiz değerleri 400 ile reddeder', async () => {
  const env = kur();
  const oncekiSimdi = seam.simdi;
  const saat = Date.parse('2026-12-31T12:00:00Z');
  seam.simdi = () => saat;
  try {
    const c = oturum(env);
    for (const headers of [
      { 'X-Rol': 'host', 'X-Bitis': String(saat + OTURUM_OMUR + OTURUM_SAAT_SAPMA + 1) },
      { 'X-Rol': 'host', 'X-Bitis': '0' },
      { 'X-Rol': 'host' },
    ]) {
      const r = await new OturumDO(c.ctx, env).fetch(new Request('https://oturum.iç/canli', { headers }));
      assert.equal(r.status, 400);
    }
    assert.equal(c.durum.yazimlar.length, 0);
    // Worker saati DO'dan 30 sn ileride olsa bile (<= OTURUM_SAAT_SAPMA) ilk bağlantı 101 ile kabul edilir.
    const sapmaliBitis = saat + OTURUM_OMUR + 30_000;
    const kabul = await new OturumDO(c.ctx, env).fetch(new Request('https://oturum.iç/canli', {
      headers: { 'X-Rol': 'host', 'X-Bitis': String(sapmaliBitis) },
    }));
    assert.equal(kabul.status, 101);
    assert.equal(c.depo.get('bitis'), sapmaliBitis);
    // Tam OTURUM_SAAT_SAPMA sınırında yeni oturum da kabul edilir.
    const c2 = env.OTURUM.calisma('d'.repeat(32));
    const sinirda = await new OturumDO(c2.ctx, env).fetch(new Request('https://oturum.iç/canli', {
      headers: { 'X-Rol': 'host', 'X-Bitis': String(saat + OTURUM_OMUR + OTURUM_SAAT_SAPMA) },
    }));
    assert.equal(sinirda.status, 101);
  } finally {
    seam.simdi = oncekiSimdi;
  }
});

test('misafir sayısı: katılma ve ayrılmada ev sahibine ve misafirlere gider; yeni ev sahibi güncel sayıyı alır; istek harcamaz', async () => {
  const env = kur();
  await oturumAc(env);
  await baglan(env, HOST);
  const ev = soketler(env)[0];
  assert.equal(sonGiden(ev, 'misafir').adet, 0);
  const evSayac = ev.deserializeAttachment().istek.adet;
  await baglan(env, GUEST, { 'CF-Connecting-IP': '198.51.100.1' });
  const m1 = soketler(env)[1];
  assert.equal(sonGiden(ev, 'misafir').adet, 1);
  assert.equal(sonGiden(m1, 'misafir').adet, 1);
  await baglan(env, GUEST, { 'CF-Connecting-IP': '198.51.100.2' });
  const m2 = soketler(env)[2];
  assert.equal(sonGiden(ev, 'misafir').adet, 2);
  assert.equal(sonGiden(m1, 'misafir').adet, 2);
  // Misafir bildirimleri ev sahibi bütçesine yazılmaz (giden mesaj ücretsiz).
  assert.equal(ev.deserializeAttachment().istek.adet, evSayac);
  const yazimOnce = oturum(env).durum.yazimlar.length;
  m1.__durum = 2;
  await new OturumDO(oturum(env).ctx, env).webSocketClose(m1, 1000, 'ayrıldı');
  assert.equal(sonGiden(ev, 'misafir').adet, 1);
  assert.equal(sonGiden(m2, 'misafir').adet, 1);
  assert.equal(sonGiden(m1, 'misafir').adet, 2, 'ayrılan misafire bildirim gitmez');
  // Hata ile düşen misafir de sayıdan çıkar.
  m2.__durum = 2;
  await new OturumDO(oturum(env).ctx, env).webSocketError(m2);
  assert.equal(sonGiden(ev, 'misafir').adet, 0);
  assert.ok(oturum(env).durum.yazimlar.length - yazimOnce <= 2, 'yalnız sinirSakla yazabilir');
  // Yeniden bağlanan ev sahibi güncel sayıyı ilk çerçevelerde alır.
  await baglan(env, GUEST, { 'CF-Connecting-IP': '198.51.100.3' });
  await baglan(env, HOST);
  const yeniEv = soketler(env).at(-1);
  assert.equal(sonGiden(yeniEv, 'misafir').adet, 1);
});

const ekleMesaji = (sarki = VIDEO) => JSON.stringify({ tip: 'ekle', sarki });
const kipMesaji = (ortak) => JSON.stringify({ tip: 'kip', ortak });

async function ortakKur() {
  const env = kur();
  await oturumAc(env);
  await baglan(env, HOST);
  await baglan(env, GUEST, { 'CF-Connecting-IP': '198.51.100.1' });
  await baglan(env, GUEST, { 'CF-Connecting-IP': '198.51.100.2' });
  const [ev, m1, m2] = soketler(env);
  return { env, ev, m1, m2 };
}

test('ortak kuyruk: çerçeve doğrulayıcıları tam iki alanı ve doğru türleri ister', () => {
  assert.equal(canliKipGecerli({ tip: 'kip', ortak: true }), true);
  assert.equal(canliKipGecerli({ tip: 'kip', ortak: 'evet' }), false);
  assert.equal(canliKipGecerli({ tip: 'kip', ortak: true, x: 1 }), false);
  assert.equal(canliKipGecerli({ tip: 'kip' }), false);
  assert.equal(canliEkleGecerli({ tip: 'ekle', sarki: VIDEO }), true);
  assert.equal(canliEkleGecerli({ tip: 'ekle', sarki: 'kisa' }), false);
  assert.equal(canliEkleGecerli({ tip: 'ekle', sarki: VIDEO, konum: 1 }), false);
  assert.equal(canliEkleGecerli({ tip: 'ekle', sarki: 42 }), false);
  assert.equal(canliEkleGecerli([VIDEO]), false);
  assert.equal(canliEkleGecerli(null), false);
});

test('ortak kuyruk kapalıyken öneri iletilmez: misafire "kapali" döner, ev sahibine hiçbir şey gitmez, durum değişmez', async () => {
  const { env, ev, m1 } = await ortakKur();
  assert.equal(sonGiden(m1, 'hos_geldin').ortak, false);
  await mesajGonder(env, ev, durumMesaji(VIDEO, 1000, true));
  const evOnce = ev.giden.length;
  await mesajGonder(env, m1, ekleMesaji('aaaaaaaaaaa'));
  assert.equal(m1.kapanis, null);
  assert.equal(sonGiden(m1, 'hata').kod, 'kapali');
  assert.equal(ev.giden.length, evOnce);
  assert.equal(oturum(env).depo.get('durum').sarki, VIDEO);
});

test('ortak kuyruk açıkken öneri yalnız ev sahibine iletilir; misafirler kipi alır; durum ve ev sahibi bütçesi değişmez', async () => {
  const { env, ev, m1, m2 } = await ortakKur();
  await mesajGonder(env, ev, durumMesaji(VIDEO, 1000, true));
  await mesajGonder(env, ev, kipMesaji(true));
  assert.equal(sonGiden(m1, 'kip').ortak, true);
  assert.equal(sonGiden(m2, 'kip').ortak, true);
  assert.equal(oturum(env).depo.get('ortak'), true);
  // Aynı kip yeniden yazılmaz (depolama yazımı yok).
  const yazimOnce = oturum(env).durum.yazimlar.filter((k) => k === 'ortak').length;
  await mesajGonder(env, ev, kipMesaji(true));
  assert.equal(oturum(env).durum.yazimlar.filter((k) => k === 'ortak').length, yazimOnce);
  const evSayac = ev.deserializeAttachment().istek.adet;
  const m2Once = m2.giden.length;
  await mesajGonder(env, m1, ekleMesaji('aaaaaaaaaaa'));
  assert.deepEqual(sonGiden(ev, 'ekle'), { tip: 'ekle', sarki: 'aaaaaaaaaaa' });
  assert.equal(m1.giden.filter((m) => m.tip === 'ekle').length, 0);
  assert.equal(m2.giden.length, m2Once, 'diğer misafirlere iletilmez');
  assert.equal(m1.kapanis, null);
  assert.equal(oturum(env).depo.get('durum').sarki, VIDEO, 'öneri durumu değiştirmez');
  assert.equal(ev.deserializeAttachment().istek.adet, evSayac, 'ev sahibi bütçesine yazılmaz');
  // Yeni bağlanan misafir kipi hos_geldin'de görür.
  await baglan(env, GUEST, { 'CF-Connecting-IP': '198.51.100.3' });
  assert.equal(sonGiden(soketler(env).at(-1), 'hos_geldin').ortak, true);
  // Kapatılınca öneri yine reddedilir.
  await mesajGonder(env, ev, kipMesaji(false));
  assert.equal(sonGiden(m1, 'kip').ortak, false);
  const evOnce = ev.giden.length;
  await mesajGonder(env, m1, ekleMesaji('bbbbbbbbbbb'));
  assert.equal(sonGiden(m1, 'hata').kod, 'kapali');
  assert.equal(ev.giden.length, evOnce);
});

test('ortak kuyruk: bozuk ya da fazla alanlı öneri ve misafirden kip/durum 1008 ile kapatır', async () => {
  for (const kotu of [
    JSON.stringify({ tip: 'ekle', sarki: 'kisa' }),
    JSON.stringify({ tip: 'ekle', sarki: VIDEO, konum: 5 }),
    JSON.stringify({ tip: 'ekle' }),
    '{bozuk',
    kipMesaji(true),
    durumMesaji(),
    'x'.repeat(CANLI_MESAJ_AZAMI + 1),
  ]) {
    const { env, ev, m1 } = await ortakKur();
    await mesajGonder(env, ev, kipMesaji(true));
    const evOnce = ev.giden.filter((m) => m.tip === 'ekle').length;
    await mesajGonder(env, m1, kotu);
    assert.deepEqual(m1.kapanis, { code: 1008, reason: 'yetkisiz' }, kotu.slice(0, 40));
    assert.equal(ev.giden.filter((m) => m.tip === 'ekle').length, evOnce);
    assert.equal(oturum(env).depo.get('ortak'), true, 'misafir kipi değiştiremez');
  }
});

test('ortak kuyruk: misafir başına dakikada EKLE_HIZ öneri; aşan soket 1008 "hız" ile kapanır, diğer misafir etkilenmez', async () => {
  const { env, ev, m1, m2 } = await ortakKur();
  await mesajGonder(env, ev, kipMesaji(true));
  for (let i = 0; i < EKLE_HIZ; i++) await mesajGonder(env, m1, ekleMesaji());
  assert.equal(m1.kapanis, null);
  assert.equal(ev.giden.filter((m) => m.tip === 'ekle').length, EKLE_HIZ);
  await mesajGonder(env, m1, ekleMesaji());
  assert.deepEqual(m1.kapanis, { code: 1008, reason: 'hız' });
  assert.equal(ev.giden.filter((m) => m.tip === 'ekle').length, EKLE_HIZ);
  await mesajGonder(env, m2, ekleMesaji());
  assert.equal(m2.kapanis, null);
  assert.equal(ev.giden.filter((m) => m.tip === 'ekle').length, EKLE_HIZ + 1);
  // Pencere dolunca yeniden önerebilir.
  const eskiSimdi = seam.simdi;
  try {
    const t = Date.now() + 61_000;
    seam.simdi = () => t;
    await mesajGonder(env, m2, ekleMesaji());
    assert.equal(m2.kapanis, null);
  } finally {
    seam.simdi = eskiSimdi;
  }
});

test('ortak kuyruk: ilk kotada soket açık kalır; 3 yok sayılan ekle sonrası 1008 ile kapanır ve başka IP etkilenmez', async () => {
  const { env, ev, m1, m2 } = await ortakKur();
  const ip = m1.deserializeAttachment().ip;
  oturum(env).depo.set('misafir_istek', { [ip]: { toplam: MISAFIR_IP_ONERI_BUTCESI - 1 } });
  await mesajGonder(env, m1, ekleMesaji());
  assert.equal(sonGiden(m1, 'hata').kod, 'kapali');
  assert.equal(oturum(env).depo.get('misafir_istek')[ip].toplam, MISAFIR_IP_ONERI_BUTCESI);
  const yazimOnce = oturum(env).durum.yazimlar.length;
  // İlk 'kota' yanıtında soket açık kalır; misafir sayısı düşmez.
  await mesajGonder(env, m1, ekleMesaji());
  assert.equal(sonGiden(m1, 'hata').kod, 'kota');
  assert.equal(m1.kapanis, null);
  assert.equal(m1.deserializeAttachment().kotaUyari, 0);
  assert.equal(sonGiden(ev, 'misafir').adet, 2);
  // Sonraki 3 ekle çerçevesi yok sayılır (yeni 'kota' veya kapanış yok, KV yazımı yok).
  for (let i = 1; i <= 3; i++) {
    await mesajGonder(env, m1, ekleMesaji());
    assert.equal(m1.kapanis, null);
    assert.equal(m1.deserializeAttachment().kotaUyari, i);
    assert.equal(m1.giden.filter((m) => m.kod === 'kota').length, 1);
  }
  assert.equal(oturum(env).durum.yazimlar.length, yazimOnce);
  // 3 yok sayılan ekle sonrası bir sonraki ekle soketi 1008 ile düşürür.
  await mesajGonder(env, m1, ekleMesaji());
  assert.deepEqual(m1.kapanis, { code: 1008, reason: 'kota' });
  assert.equal(sonGiden(ev, 'misafir').adet, 1);
  assert.equal(sonGiden(m2, 'misafir').adet, 1);
  assert.equal((await baglan(env, GUEST, { 'CF-Connecting-IP': '198.51.100.1' })).status, 101);
  // Kota sonrası gelen geçersiz çerçeve hemen 1008 'yetkisiz' ile kapanır.
  const m1Yeni = soketler(env).at(-1);
  await mesajGonder(env, m1Yeni, durumMesaji());
  assert.deepEqual(m1Yeni.kapanis, { code: 1008, reason: 'yetkisiz' });
  await mesajGonder(env, ev, kipMesaji(true));
  await mesajGonder(env, m2, ekleMesaji());
  assert.equal(sonGiden(ev, 'ekle').sarki, VIDEO);
});

test('ortak kuyruk: iki soket ve yeniden bağlantı aynı kalıcı hız penceresini paylaşır', async () => {
  const { env, ev, m1 } = await ortakKur();
  const ip = { 'CF-Connecting-IP': '198.51.100.1' };
  assert.equal((await baglan(env, GUEST, ip)).status, 101);
  const m3 = soketler(env).at(-1);
  await mesajGonder(env, ev, kipMesaji(true));
  for (let i = 0; i < EKLE_HIZ; i++) await mesajGonder(env, i % 2 ? m1 : m3, ekleMesaji());
  await new OturumDO(oturum(env).ctx, env).webSocketClose(m1, 1000, '');
  assert.equal((await baglan(env, GUEST, ip)).status, 101);
  const yeniden = soketler(env).at(-1);
  await mesajGonder(env, yeniden, ekleMesaji());
  assert.equal(yeniden.kapanis?.reason, 'hız');
  assert.equal(ev.giden.filter((m) => m.tip === 'ekle').length, EKLE_HIZ);
});

test('bağlantı kotası dolan IP DO uyandırmaz; başka IP ve ev sahibi bağlanabilir', async () => {
  const env = kur();
  await oturumAc(env);
  const ip = { 'CF-Connecting-IP': '198.51.100.1' };
  await baglan(env, GUEST, ip);
  const [m1] = soketler(env);
  env.DB.sqlite.prepare('UPDATE dinleme_oturumu SET misafir_baglanti = ?').run(
    JSON.stringify({ adet: MISAFIR_IP_BAGLANTI_BUTCESI, [m1.deserializeAttachment().ip]: MISAFIR_IP_BAGLANTI_BUTCESI }),
  );
  const once = env.OTURUM.cagri;
  const ret = await baglan(env, GUEST, ip);
  assert.equal(ret.status, 429);
  assert.equal(ret.headers.get('Retry-After'), '3600');
  assert.equal(env.OTURUM.cagri, once);
  assert.equal((await baglan(env, GUEST, { 'CF-Connecting-IP': '198.51.100.2' })).status, 101);
  assert.equal((await baglan(env, HOST)).status, 101);
});

test('ev sahibi soket hatasında ev_kapandi bir kez gider ve kip kalıcı kalır', async () => {
  const { env, ev, m1, m2 } = await ortakKur();
  await mesajGonder(env, ev, kipMesaji(true));
  ev.close = () => {};
  const c = oturum(env);
  await new OturumDO(c.ctx, env).webSocketError(ev);
  await new OturumDO(c.ctx, env).webSocketClose(ev, 1000, '');
  assert.equal(m1.giden.filter((m) => m.kod === 'ev_kapandi').length, 1);
  assert.equal(m2.giden.filter((m) => m.kod === 'ev_kapandi').length, 1);
  assert.equal((await baglan(env, HOST)).status, 101);
  assert.equal(sonGiden(soketler(env).at(-1), 'hos_geldin').ortak, true);
  assert.equal(sonGiden(soketler(env).at(-1), 'misafir').adet, 2);
});


test('günlük konuk kapasitesi dolunca DO çağrısı yapılmaz, ev sahibi bağlanabilir', async () => {
  const env = kur();
  const tarih = new Date();
  const gun = gunBul(tarih);
  await oturumAc(env, HOST, { konuk: GUEST }, OTURUM, tarih);
  env.DB.sqlite.prepare('INSERT INTO butce (anahtar, adet, gun) VALUES (?, ?, ?)').run(
    'do_misafir:' + gun, DO_GUNLUK_MISAFIR_BAGLANTI, gun,
  );
  assert.equal((await baglan(env, GUEST, {}, tarih)).status, 503);
  assert.equal(env.OTURUM.cagri, 0);
  assert.deepEqual(JSON.parse(env.DB.sqlite.prepare('SELECT misafir_baglanti FROM dinleme_oturumu').get().misafir_baglanti), {});
  assert.equal((await baglan(env, HOST, {}, tarih)).status, 101);
});


test('UTC devrinde yeniden bağlanan konuk aynı IP öneri kotasını korur', async () => {
  const env = kur();
  const oncekiSimdi = seam.simdi;
  let simdi = Date.parse('2026-12-31T23:59:50Z');
  const ip = { 'CF-Connecting-IP': '198.51.100.1' };
  seam.simdi = () => simdi;
  try {
    await oturumAc(env, HOST, { konuk: GUEST }, OTURUM, new Date(simdi));
    await baglan(env, HOST, {}, new Date(simdi));
    await baglan(env, GUEST, ip, new Date(simdi));
    const [ev, konuk] = soketler(env);
    await mesajGonder(env, ev, kipMesaji(true));
    await mesajGonder(env, konuk, ekleMesaji());
    const kimlik = konuk.deserializeAttachment().ip;
    simdi += 11_000;
    assert.equal((await baglan(env, HOST, {}, new Date(simdi))).status, 101);
    const yazimOnce = oturum(env).durum.yazimlar.length;
    await mesajGonder(env, konuk, ekleMesaji());
    assert.equal(konuk.kapanis?.reason, 'gün devri');
    assert.equal(oturum(env).durum.yazimlar.length, yazimOnce);
    assert.equal((await baglan(env, GUEST, ip, new Date(simdi))).status, 101);
    const yeniden = soketler(env).at(-1);
    assert.equal(yeniden.deserializeAttachment().ip, kimlik);
    await mesajGonder(env, yeniden, ekleMesaji());
    assert.equal(oturum(env).depo.get('misafir_istek')[kimlik].toplam, 2);
  } finally {
    seam.simdi = oncekiSimdi;
  }
});

test('DO tarafından 429/503 ile reddedilen konuk yükseltmeleri misafir_baglanti ve do_misafir kotasını yakmaz', async () => {
  const env = kur();
  const oncekiSimdi = seam.simdi;
  const simdi = Date.parse('2026-12-31T12:00:00Z');
  seam.simdi = () => simdi;
  try {
    const tarih = new Date(simdi);
    const gun = gunBul(tarih);
    await oturumAc(env, HOST, { konuk: GUEST }, OTURUM, tarih);
    const ip1 = { 'CF-Connecting-IP': '198.51.100.1' };
    for (let i = 0; i < MISAFIR_IP_SINIRI; i++) {
      assert.equal((await baglan(env, GUEST, ip1, tarih)).status, 101);
    }
    const m1Ip = soketler(env)[0].deserializeAttachment().ip;
    // Aynı IP'den 3. eşzamanlı soket DO'dan 429 alır; kotayı artırmamalı.
    assert.equal((await baglan(env, GUEST, ip1, tarih)).status, 429);
    assert.equal((await baglan(env, GUEST, ip1, tarih)).status, 429);
    let bag = JSON.parse(env.DB.sqlite.prepare('SELECT misafir_baglanti FROM dinleme_oturumu').get().misafir_baglanti);
    assert.equal(bag[m1Ip], MISAFIR_IP_SINIRI);
    assert.equal(bag.adet, MISAFIR_IP_SINIRI);
    assert.equal(
      env.DB.sqlite.prepare('SELECT adet FROM butce WHERE anahtar = ?').get('do_misafir:' + gun).adet,
      MISAFIR_IP_SINIRI,
    );
    // Odayı MISAFIR_SINIRI'na doldur; 21. konuk DO'dan 503 dolu alır ve kotayı artırmaz.
    for (let i = MISAFIR_IP_SINIRI; i < MISAFIR_SINIRI; i++) {
      assert.equal((await baglan(env, GUEST, { 'CF-Connecting-IP': `198.51.100.${i + 10}` }, tarih)).status, 101);
    }
    assert.equal((await baglan(env, GUEST, { 'CF-Connecting-IP': '198.51.100.200' }, tarih)).status, 503);
    assert.equal((await baglan(env, GUEST, { 'CF-Connecting-IP': '198.51.100.201' }, tarih)).status, 503);
    bag = JSON.parse(env.DB.sqlite.prepare('SELECT misafir_baglanti FROM dinleme_oturumu').get().misafir_baglanti);
    assert.equal(bag.adet, MISAFIR_SINIRI);
    assert.equal(
      env.DB.sqlite.prepare('SELECT adet FROM butce WHERE anahtar = ?').get('do_misafir:' + gun).adet,
      MISAFIR_SINIRI,
    );
  } finally {
    seam.simdi = oncekiSimdi;
  }
});
