// Çalışma zamanına bağlı olmayan sabitler ve test dikişi. Bu dosya worker.js'den ayrıdır: workerd
// ana modülün her export'unu giriş noktası sanıp düz değerleri reddeder ("Incorrect type for map entry").
// Üretim davranışı değişmez: worker.js bu adları içe aktarır, yalnız dışa aktarım yolu değişir.

export const GUNLUK_GERI_BILDIRIM = 500;
export const GUNLUK_YAZIM_BUTCESI = 60000;
export const MALIYET_SANATCI = 2;
export const MALIYET_SARKI = 5;
export const MALIYET_GERI = 3;
export const DISCORD_SAATLIK = 20;
export const GUNLUK_SINIR = 2000;
export const GUNLUK_YENI_SARKI = 2000;
export const GUNLUK_YENI_SANATCI = 2000;
export const OKU = 'SELECT adet FROM dinleme WHERE sanatci = ?1 AND ay = ?2';
export const OTURUM_OMUR = 6 * 3_600_000;
export const OTURUM_MEZAR_SURESI = 24 * 3_600_000;
export const OTURUM_SAAT_SAPMA = 60_000;
export const OTURUM_YAZIM_BUTCESI = 30000;
export const OTURUM_YENI_IP_GUNLUK = 4;
// D1 satır yazım maliyeti (oluşturma: yeniip + do_oturum + oturum + satır/indeks + olası 429 bayrağı + cron silme + bütçe budama).
export const MALIYET_YENI = 9;
export const MISAFIR_SINIRI = 20;
export const MISAFIR_IP_SINIRI = 2;
export const CANLI_MESAJ_AZAMI = 384;
export const CANLI_HIZ = 30;
export const CANLI_BAGLANTI_IP_HIZ = 6;
// Ortak kuyruk: misafir başına dakikada en çok bu kadar "ekle" önerisi; aşan soket 1008 ile kapanır.
export const EKLE_HIZ = 10;
export const KONUM_KAYIT_ARALIK = 60_000;
// Oturum ömrü boyunca ev sahibi DO istek ve konuk bağlantı denemesi üst sınırları.
export const OTURUM_GUNLUK_ISTEK = 400;
export const OTURUM_MISAFIR_GUNLUK_ISTEK = 100;
// IP başına oturum ömrü kotaları; bağlantı denemesi ve öneri birbirinden bağımsızdır.
export const MISAFIR_IP_BAGLANTI_BUTCESI = 20;
export const MISAFIR_IP_ONERI_BUTCESI = 20;
export const ISTEK_KAYIT_ADIMI = 50;
// Küresel DO ücretsiz plan bütçeleri (100 bin/gün sınırının altında %20 güvenlik payı).
export const DO_GUNLUK_ISTEK_BUTCESI = 80_000;
export const DO_GUNLUK_YAZIM_BUTCESI = 80_000;
// En kötü durum DO depolama temizliği: bitis + durum + istek + misafir_istek + sinir + ortak + alarm (7 yazım).
export const OTURUM_DO_TEMIZLIK_YAZIM = 7;
// Ayrı günlük sayaç her konuk yükseltmesinden önce kotada yer ayırır. Her bağlantı için
// yükseltme, konuk IP'sinin tüm önerileri, kota reddi, hata ve kapanış tam istek olarak bütçelenir.
export const DO_GUNLUK_MISAFIR_BAGLANTI = 600;
export const MISAFIR_DO_ISTEK_PAYI = MISAFIR_IP_ONERI_BUTCESI + 4;
export const MISAFIR_DO_YAZIM_PAYI = MISAFIR_IP_ONERI_BUTCESI + 1;
// Eski günden kalan soketler yeni kota ayırmadan yazamaz; kapanışları istek payına dahildir.
export const OTURUM_DO_ISTEK_PAYI = OTURUM_GUNLUK_ISTEK + 3 + (2 + MISAFIR_SINIRI);
export const OTURUM_DO_YAZIM_PAYI = 2 +
  Math.ceil(OTURUM_GUNLUK_ISTEK / ISTEK_KAYIT_ADIMI) +
  OTURUM_GUNLUK_ISTEK + 2 * OTURUM_DO_TEMIZLIK_YAZIM;
export const OTURUM_GUNLUK_OTURUM = Math.min(
  Math.floor((DO_GUNLUK_ISTEK_BUTCESI - DO_GUNLUK_MISAFIR_BAGLANTI * MISAFIR_DO_ISTEK_PAYI) / OTURUM_DO_ISTEK_PAYI),
  Math.floor((DO_GUNLUK_YAZIM_BUTCESI - DO_GUNLUK_MISAFIR_BAGLANTI * MISAFIR_DO_YAZIM_PAYI) / OTURUM_DO_YAZIM_PAYI),
);

export const seam = {
  simdi: () => Date.now(),
  ciftYarat: () => new globalThis.WebSocketPair(),
  yukseltmeYaniti: (istemci) => new Response(null, { status: 101, webSocket: istemci }),
  otomatikYanit: (ctx) => ctx.setWebSocketAutoResponse(
    new globalThis.WebSocketRequestResponsePair('ping', 'pong'),
  ),
  baglantiHiz: new Map(),
};

export const UPSERT = 'INSERT INTO dinleme (sanatci, ay, adet, gun, gun_adet) SELECT ?1, ?2, 1, ?3, 1 ' +
  'WHERE EXISTS (SELECT 1 FROM dinleme WHERE sanatci = ?1 AND ay = ?2) ' +
  'OR COALESCE((SELECT adet FROM yeni_sanatci_gunluk WHERE gun = ?3), 0) < ?5 ' +
  'ON CONFLICT(sanatci, ay) DO UPDATE SET ' +
  'adet = adet + 1, ' +
  'gun_adet = CASE WHEN gun != ?3 THEN 1 ELSE gun_adet + 1 END, ' +
  'gun = ?3 ' +
  'WHERE gun != ?3 OR gun_adet < ?4';

export const SARKI_UPSERT = 'INSERT INTO sarki_dinleme (sarki, toplam, ay, ay_adet, gun, gun_adet) SELECT ?1, 1, ?2, 1, ?3, 1 ' +
  'WHERE EXISTS (SELECT 1 FROM sarki_dinleme WHERE sarki = ?1) ' +
  'OR COALESCE((SELECT adet FROM yeni_sarki_gunluk WHERE gun = ?3), 0) < ?5 ' +
  'ON CONFLICT(sarki) DO UPDATE SET ' +
  'toplam = toplam + CASE WHEN gun != ?3 OR gun_adet < ?4 THEN 1 ELSE 0 END, ' +
  'ay_adet = CASE WHEN ay != ?2 THEN (CASE WHEN gun != ?3 OR gun_adet < ?4 THEN 1 ELSE 0 END) ' +
  'ELSE ay_adet + (CASE WHEN gun != ?3 OR gun_adet < ?4 THEN 1 ELSE 0 END) END, ' +
  'gun_adet = CASE WHEN gun != ?3 THEN 1 WHEN gun_adet < ?4 THEN gun_adet + 1 ELSE gun_adet END, ' +
  'gun = ?3, ay = ?2 ' +
  'WHERE gun != ?3 OR gun_adet < ?4';

export const HARCA = 'INSERT INTO butce (anahtar, adet, gun) SELECT ?1, ?2, ?4 WHERE ?2 <= ?3 ' +
  'ON CONFLICT(anahtar) DO UPDATE SET adet = adet + ?2 WHERE adet + ?2 <= ?3';
