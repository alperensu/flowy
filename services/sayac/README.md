# Flowy dinlenme sayacı

Sanatçı başına aylık "Flowy dinlenmesi" sayan, bağımlılıksız bir Cloudflare Worker. Yalnızca YouTube kanal kimliği ve ay başına toplam saklanır; IP, kullanıcı aracısı, hesap ya da şarkı bilgisi saklanmaz ve loglanmaz.

## Uç noktalar

- `POST /v1/dinleme` gövde `{"sanatci":"UC..."}` (en çok 1 KB). Ay istemciden alınmaz, sunucu saatiyle UTC `YYYY-MM` olarak belirlenir. Atomik UPSERT yapar, `204` döner.
- `GET /v1/sanatci/<kimlik>` bu ayın sayısını `{"ay":"2026-12","dinlenme":42}` olarak döner (`Cache-Control: public, max-age=300`).
- Diğer yollar `404`, diğer yöntemler `405`. CORS başlığı gönderilmez (masaüstü istemci).

## Bağlamalar

| Ad | Tür | Not |
|----|-----|-----|
| `DB` | D1 | veritabanı adı `flowy-sayac`, şema `schema.sql` |
| `SINIR` | Rate Limiting (`ratelimit`) | `namespace_id` 1001, `simple: { limit: 30, period: 60 }`; anahtar `CF-Connecting-IP` (yalnız geçici, saklanmaz). Bağlama yoksa Worker sınırsız çalışır. |

Örnek `wrangler.jsonc` parçası:

```jsonc
{
  "name": "flowy-sayac",
  "main": "worker.js",
  "compatibility_date": "2026-12-01",
  "d1_databases": [{ "binding": "DB", "database_name": "flowy-sayac", "database_id": "<D1 kimliği>" }],
  "ratelimits": [{ "name": "SINIR", "namespace_id": "1001", "simple": { "limit": 30, "period": 60 } }]
}
```

## Kurulum ve test

```
wrangler d1 execute flowy-sayac --remote --file services/sayac/schema.sql
wrangler deploy
node --test services/sayac
```

İstemci adresi `crates/flowy-import/src/counter.rs` içindeki tek sabittedir (`flowy-sayac.alperensu.workers.dev`).
