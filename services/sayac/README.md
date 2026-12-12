# Flowy dinlenme sayacı

Sanatçı başına aylık "Flowy dinlenmesi" sayan, bağımlılıksız bir Cloudflare Worker. Yalnızca YouTube kanal kimliği ve ay başına toplam saklanır; IP, kullanıcı aracısı, hesap ya da şarkı bilgisi saklanmaz ve loglanmaz.

## Uç noktalar

- `POST /v1/dinleme` gövde `{"sanatci":"UC..."}` (en çok 1 KB). Ay istemciden alınmaz, sunucu saatiyle UTC `YYYY-MM` olarak belirlenir. Atomik UPSERT yapar, `204` döner.
- `GET /v1/sanatci/<kimlik>` bu ayın sayısını `{"ay":"2026-12","dinlenme":42}` olarak döner (`Cache-Control: public, max-age=300`).
- `POST /v1/dinleme` gövdesi isteğe bağlı `"sarki"` (11 karakterlik YouTube video kimliği) de taşıyabilir: sanatçıyla birlikte, tek toplu işlemde artar. Yanlış biçim `400`.
- `GET /v1/sarki/<video kimliği>` → `{"ay":"2026-12","dinlenme":bu ay,"toplam":tüm zamanlar}`; `GET /v1/sarkilar?idler=a,b,...` (en çok 50) aynı bilgiyi toplu verir (`{"ay","sarkilar":{kimlik:{dinlenme,toplam}}}`, hiç dinlenmemiş şarkılar yer almaz). Hepsi `Cache-Control: public, max-age=300`.
- `POST /v1/geri-bildirim` gövde `{"puan":1-5,"metin":"≤2000 karakter (isteğe bağlı)","surum":"≤20 karakter"}`. D1 `geri_bildirim` tablosuna yazar, `204` döner; IP ve kullanıcı aracısı saklanmaz. Kendi hız kovası (`geri:`) ve günde en çok 500 kayıt sınırı vardır. `DISCORD_WEBHOOK` adlı Worker gizlisi tanımlıysa kısa bir embed oradan da iletilir (adres kodda yer almaz: `wrangler secret put DISCORD_WEBHOOK`).
- Diğer yollar `404`, diğer yöntemler `405`. CORS başlığı gönderilmez (masaüstü istemci).

## Bağlamalar

| Ad | Tür | Not |
|----|-----|-----|
| `DB` | D1 | veritabanı adı `flowy-sayac`, şema `migrations/` (wrangler d1 migrations) |
| `SINIR` | Rate Limiting (`ratelimit`) | **Dağıtımda zorunlu.** `namespace_id` 1001, `simple: { limit: 30, period: 60 }`; anahtar `oku:`/`yaz:` + `CF-Connecting-IP` (yalnız geçici, saklanmaz). Bağlama tanımlı olup hata verirse istekler 503 ile reddedilir (kapalı davranış); bağlama hiç yoksa yazma uçları (`POST`) 503 ile reddedilir; yalnız yerel geliştirmede `YEREL_GELISTIRME=1` değişkeniyle açılır. |
| `GUNLUK_SINIR` | değişken (isteğe bağlı) | Sanatçı başına günlük artış üst sınırı, varsayılan 2000. Aşılınca istek 204 döner ama sayaç artmaz. |

Örnek `wrangler.jsonc` parçası:

```jsonc
{
  "name": "flowy-sayac",
  "main": "worker.js",
  "compatibility_date": "2026-12-01",
  "d1_databases": [{ "binding": "DB", "database_name": "flowy-sayac", "database_id": "<D1 kimliği>" }],
  "ratelimits": [{ "name": "SINIR", "namespace_id": "1001", "simple": { "limit": 30, "period": 60 } }],
  "triggers": { "crons": ["0 3 * * 1"] },
  "observability": { "enabled": false }
}
```

Gizlilik için `observability` kapalı tutulmalı (Workers Logs istek yolunu ve IP'yi kaydeder). Haftalık cron, 13 aydan eski aylık ve şarkı satırlarını ve eski günlük kota satırlarını siler. Yeni şarkı satırı sayısı küresel olarak günde 2000 ile sınırlıdır; yalnız geçerli 11 karakterlik kimlikler sayılır.

## Kurulum ve test

```
wrangler d1 migrations apply flowy-sayac --remote   # migrations/ klasörü; önceki şemadan da yükseltir
wrangler deploy
node --test services/sayac
```

İstemci adresi `crates/flowy-import/src/counter.rs` içindeki tek sabittedir (`flowy-sayac.alperensu.workers.dev`).
