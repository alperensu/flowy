import assert from 'node:assert/strict';
import { readFileSync, readdirSync } from 'node:fs';
import { DatabaseSync } from 'node:sqlite';
import { test } from 'node:test';
import {
  CANLI_HIZ, CANLI_MESAJ_AZAMI, ISTEK_KAYIT_ADIMI, MISAFIR_SINIRI, OTURUM_GUNLUK_ISTEK, OTURUM_OMUR, seam,
} from './sabitler.js';
import {
  OturumDO, canliDurumGecerli, gunBul, handle,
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

/** WebSocket sunucu ucu taklidi: etiketler, ek veri, giden çerçeveler ve kapanış. */
function soket() {
  return {
    __acik: false,
    get readyState() { return this.__acik ? 1 : 3; },
    __tags: [],
    __ek: null,
    giden: [],
    kapanis: null,
    send(m) { this.giden.push(JSON.parse(m)); },
    close(code, reason) { this.__acik = false; this.kapanis = { code, reason }; },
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
    acceptWebSocket(ws, tags = []) { ws.__tags = tags; ws.__acik = true; soketler.push(ws); },
    getWebSockets(tag) {
      return soketler.filter((s) => s.__acik && (tag === undefined || s.__tags.includes(tag)));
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
  globalThis.WebSocketRequestResponsePair = class {
    constructor(istek, yanit) { this.istek = istek; this.yanit = yanit; }
  };
  const env = { DB: sahteDb(), YEREL_GELISTIRME: '1' };
  env.OTURUM = oturumAdAlani(env);
  return env;
}

const oturumAc = (env, token = HOST, govde = { konuk: GUEST }) => handle(new Request(
  `${URL_BASE}/v1/oturum/${OTURUM}`,
  { method: 'POST', headers: { 'Content-Type': 'application/json', ...yetkili(token) }, body: JSON.stringify(govde) },
), env, new Date());

const baglan = (env, token, ek = {}) => handle(new Request(
  `${URL_BASE}/v1/oturum/${OTURUM}/canli`,
  { headers: { Upgrade: 'websocket', ...(token ? yetkili(token) : {}), ...ek } },
), env, new Date());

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

test('oturum oluşturma: ev sahibi anahtarıyla 204; aynı anahtar idempotent; yabancı 403; anahtarsız 401; D1 ham anahtar tutmaz', async () => {
  const env = kur();
  assert.equal((await oturumAc(env)).status, 204);
  assert.equal((await oturumAc(env)).status, 204);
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

test('ev sahibi durum yayınlar, misafir alır; misafir mesaj gönderemez ve durum değişmez', async () => {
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
  await mesajGonder(env, misafir, durumMesaji('aaaaaaaaaaa', 9, false));
  assert.equal(sonGiden(misafir, 'hata').kod, 'yetkisiz');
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

test('bir dakikada ev sahibi ve 20 misafir kabul edilir; 21. misafir 503 alır, 31. bağlantı 429 alır', async () => {
  const env = kur();
  const config = readFileSync(new URL('./wrangler.jsonc', import.meta.url), 'utf8');
  const { ratelimits } = JSON.parse(config.replace(/^\s*\/\/.*$/gm, ''));
  const { limit, period } = ratelimits.find((rule) => rule.name === 'SINIR_OTURUM_KIMLIK').simple;
  assert.equal(period, 60);
  let deneme = 0;
  env.SINIR_OTURUM_KIMLIK = {
    async limit({ key }) {
      assert.equal(key, `oturumKimlik:${OTURUM}`);
      return { success: ++deneme <= limit };
    },
  };
  await oturumAc(env);
  assert.equal((await baglan(env, HOST)).status, 101);
  for (let i = 0; i < MISAFIR_SINIRI; i++) assert.equal((await baglan(env, GUEST)).status, 101);
  assert.equal((await baglan(env, GUEST)).status, 503);
  assert.equal(soketler(env).filter((s) => s.__tags.includes('misafir')).length, MISAFIR_SINIRI);
  for (let i = deneme; i < limit; i++) assert.equal((await baglan(env, GUEST)).status, 503);
  assert.equal((await baglan(env, GUEST)).status, 429);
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

test('ev sahibi ayrılınca misafirlere ev_kapandi gider; misafir ayrılması bildirilmez', async () => {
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

test('günlük DO istek bütçesi dolunca yeni bağlantı 429 alır ve açık soketler 4029 ile kapanır', async () => {
  const env = kur();
  await oturumAc(env);
  await baglan(env, HOST);
  await baglan(env, GUEST);
  oturum(env).depo.set('istek', { gun: gunBul(new Date()), adet: OTURUM_GUNLUK_ISTEK });
  const r = await baglan(env, GUEST);
  assert.equal(r.status, 429);
  assert.ok(soketler(env).every((s) => s.kapanis?.code === 4029));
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

test('istek sayacı gün değişiminde sıfırlanır ve her olayda yeniden uyanan örnekte tam sayıyı korur', async () => {
  const env = kur();
  await oturumAc(env);
  await baglan(env, HOST);
  const [ev] = soketler(env);
  oturum(env).depo.set('istek', { gun: '1999-01-01', adet: OTURUM_GUNLUK_ISTEK });
  await baglan(env, GUEST);
  const misafir = soketler(env).at(-1);
  const c = oturum(env);
  assert.deepEqual(c.depo.get('istek'), { gun: gunBul(new Date()), ust: ISTEK_KAYIT_ADIMI });
  assert.equal(ev.deserializeAttachment().istek.adet, 1);
  for (let adet = 1; adet < OTURUM_GUNLUK_ISTEK; ++adet) {
    assert.equal(new OturumDO(c.ctx, env).istekHarca(), true);
  }
  assert.equal(ev.deserializeAttachment().istek.adet, OTURUM_GUNLUK_ISTEK);
  assert.equal(misafir.deserializeAttachment().istek.adet, OTURUM_GUNLUK_ISTEK);
  assert.equal((await baglan(env, GUEST)).status, 429);
  assert.equal(c.durum.yazimlar.filter((key) => key === 'istek').length,
    1 + OTURUM_GUNLUK_ISTEK / ISTEK_KAYIT_ADIMI);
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
