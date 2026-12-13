# Flowy dinlenme sayacı

Sanatçı başına aylık "Flowy dinlenmesi" sayan, bağımlılıksız bir Cloudflare Worker. Yalnızca YouTube kanal kimliği ve ay başına toplam, ayrıca isteğe bağlı YouTube video (şarkı) kimliği ve şarkı başına toplam saklanır; IP, kullanıcı aracısı ve hesap saklanmaz ve loglanmaz.

## Uç noktalar

- `POST /v1/dinleme` gövde `{"sanatci":"UC..."}` (en çok 1 KB). Ay istemciden alınmaz, sunucu saatiyle UTC `YYYY-MM` olarak belirlenir. Atomik UPSERT yapar, `204` döner.
- `GET /v1/sanatci/<kimlik>` bu ayın sayısını `{"ay":"2026-12","dinlenme":42}` olarak döner (`Cache-Control: public, max-age=300`).
- `POST /v1/dinleme` gövdesi isteğe bağlı `"sarki"` (11 karakterlik YouTube video kimliği) de taşıyabilir: sanatçıyla birlikte, tek toplu işlemde artar. Yanlış biçim `400`.
- `GET /v1/sarki/<video kimliği>` → `{"ay":"2026-12","dinlenme":bu ay,"toplam":tüm zamanlar}`; `GET /v1/sarkilar?idler=a,b,...` (en çok 50) aynı bilgiyi toplu verir (`{"ay","sarkilar":{kimlik:{dinlenme,toplam}}}`, hiç dinlenmemiş şarkılar yer almaz). Hepsi `Cache-Control: public, max-age=300`.
- `POST /v1/geri-bildirim` gövde `{"puan":1-5,"metin":"≤2000 karakter (isteğe bağlı)","surum":"≤20 karakter"}`. D1 `geri_bildirim` tablosuna yazar, `204` döner; IP ve kullanıcı aracısı saklanmaz. Kendi hız kovası (`geri:`) ve günde en çok 500 kayıt sınırı vardır. `DISCORD_WEBHOOK` adlı Worker gizlisi tanımlıysa kısa bir embed oradan da iletilir (adres kodda yer almaz: `wrangler secret put DISCORD_WEBHOOK`).
- `POST /v1/cokme` gövde `{"version","os","kind":"cokme"|"donma","consent":"cokme-v1","message","backtrace","log_tail"}` (en çok 40 KB; ileti ≤4000, yığın ve günlük ≤16 KB karakter). Uygulama yalnız kullanıcı onayıyla gönderir; sunucu `consent` beyanı yoksa ya da `cokme-v1` değilse `400` döner (beyan gerçek tıklamayı bağımsız kanıtlamaz, yalnız onaysız istemcileri eler); kullanıcı klasörü ve gizli değerler istemcide maskelenir. D1 `cokme` tablosuna yazar (göç 0004), `204` döner; IP ve kullanıcı aracısı saklanmaz. `SINIR_GERI` bağlamasını `cokme:` anahtar önekiyle kullanır, günde en çok `GUNLUK_COKME` (300) rapor kabul eder (aşınca `429`). `DISCORD_WEBHOOK` varsa yalnız kısa bir özet (sürüm, tür, iletinin ilk satırı, bugünkü aynı rapor sayısı) geri bildirimle ortak saatlik sınır içinde iletilir. Haftalık cron 14 günden eski raporları siler (en kötü durumda ~150 MB).
- Diğer yollar `404`, diğer yöntemler `405`. CORS başlığı gönderilmez (masaüstü istemci).
- Tüm `POST` uçları `Content-Type: application/json` ister (`415`). Küresel günlük yazım bütçesi ya da kota dolunca yazma uçları `503 {"hata":"kapasite"}` döner; istemci bunu sessizce atlar.

## Sınırlar (varsayılanlar)

| Sınır | Değer | Ayar |
|-------|-------|------|
| IP başına okuma (`SINIR`, `oku:`) | 30 / 60 sn | `wrangler.jsonc` ratelimits |
| IP başına dinleme yazımı (`SINIR_YAZ`, `yaz:`) | 10 / 60 sn | `wrangler.jsonc` ratelimits |
| IP başına geri bildirim (`SINIR_GERI`, `geri:`) | 3 / 60 sn | `wrangler.jsonc` ratelimits |
| Küresel günlük D1 satır yazımı bütçesi | 60000 (ücretsiz plan tavanı 100000) | `GUNLUK_YAZIM_BUTCESI` |
| Sanatçı başına günlük artış | 2000 | `GUNLUK_SINIR` |
| Günde yeni şarkı satırı | 2000 | `GUNLUK_YENI_SARKI` |
| Günde yeni (sanatçı, ay) satırı | 2000 | `GUNLUK_YENI_SANATCI` |
| Günde geri bildirim kaydı | 500 | `GUNLUK_GERI_BILDIRIM` |
| Saatte Discord'a iletilen geri bildirim (fazlası yalnız saklanır) | 20 | `DISCORD_SAATLIK` |

Yazım bütçesi `butce` tablosunda UTC günü başına tek koşullu artışla harcanır. İstek başına maliyet: yalnız sanatçı 2, şarkılı 5, geri bildirim 3 satır (satır + indeks + bütçe satırı, en kötü durum). Bütçe dolunca hiçbir şey yazılmaz. Okumalar bütçeye girmez. Sunucu tarafı kenar önbelleği yoktur (workers.dev üzerinde işe yaramaz); `Cache-Control` başlığı yalnız istemci içindir.

## Bağlamalar

| Ad | Tür | Not |
|----|-----|-----|
| `DB` | D1 | veritabanı adı `flowy-sayac`, şema `migrations/` (wrangler d1 migrations) |
| `SINIR`, `SINIR_YAZ`, `SINIR_GERI` | Rate Limiting (`ratelimits`) | **Dağıtımda zorunlu**, namespace 1001/1002/1003. Anahtar kova adı + `CF-Connecting-IP` (yalnız geçici, saklanmaz). Bağlama yoksa ya da hata verirse o kovanın uçları (GET dahil) 503 ile reddedilir; yalnız yerel geliştirmede `YEREL_GELISTIRME=1` ile açılır (üretimde tanımlanmaz). |
| `DISCORD_WEBHOOK` | gizli | isteğe bağlı; `wrangler secret put`. Geri bildirim metni Discord biçiminden arındırılıp (kaçırılarak) en çok 1000 karakter iletilir, bahsetme kapalıdır; iletim yanıtı geciktirmez (`ctx.waitUntil`). |

Yapılandırma `wrangler.jsonc` dosyasındadır (sınırlar `vars` içinde). Gizlilik için `observability` kapalıdır (Workers Logs istek yolunu ve IP'yi kaydeder). Haftalık cron, 13 aydan eski aylık sanatçı satırlarını, 180 günden eski geri bildirimi ve eski günlük kota/bütçe satırlarını siler. Şarkı satırları ve "tüm zamanlar" toplamları silinmez (büyüme günlük yeni şarkı kotasıyla sınırlıdır).

## Kurulum ve test

```
wrangler d1 migrations apply flowy-sayac --remote   # migrations/ klasörü, ad sırasıyla (0001, 0002, 0003, 0004)
wrangler deploy
node --test services/sayac
```

İstemci adresi `crates/flowy-import/src/counter.rs` içindeki tek sabittedir (`flowy-sayac.alperensu.workers.dev`).

## Birlikte dinle ve uygulama köprüsü (dal discord-birlikte)

Kendi başına bir blok: `worker.js` dosya sonundaki "BİRLİKTE DİNLE" bölümü, `migrations/0005_birlikte_dinle.sql`
(0004 numarası oyun-cokme dalındaki `0004_cokme.sql` içindir) ve `wrangler.jsonc` içindeki `SINIR_OTURUM_*`
bağlamaları (namespace 1004/1005/1006), `OTURUM_*` değişkenleri ile dakikalık cron.

- `GET /ac?t=sarki|sanatci|album|katil&id=…` (`katil`: birlikte dinleme jetonu, `s2.` + `[0-9A-Za-z._-]`, en çok 128): Flowy'yi `flowy://` ile açan köprü sayfası (sıkı CSP, nonce).
- `POST /v1/oturum/<id>` (ev sahibi, `Authorization: Bearer <anahtar>`, gövde `{"konuk":"<32 hex>"}`): oturumu kaydeder
  (D1 `dinleme_oturumu`: yalnız anahtar ve konuk özetleri, bitiş). Yeni kimlik IP başına günde en çok 20 kez açılır.
  Aynı anahtarla tekrar 204; farklı anahtar 403.
- `GET /v1/oturum/<id>/canli` (WebSocket yükseltmesi, `Authorization: Bearer <anahtar>`): Worker önce D1'de
  yetkiyi denetler (anahtarsız/yanlış istek Durable Object'e ulaşmaz), rolü (ev sahibi ya da konuk) `X-Rol` ile
  `OturumDO`'ya verir. Canlı durum protokolü ve sınırları `worker.js` içindeki blok başlığında.
  Eski HTTP yoklama uçları (GET durum, GET dinleyen) kaldırıldı.
- Wrangler: `durable_objects` bağlaması `OTURUM` (sınıf `OturumDO`), `migrations` v1 `new_sqlite_classes`.
  Durable Object'in D1 migration dosyası yoktur; D1 migration'ları değişmedi.
