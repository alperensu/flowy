# flowy-integrations

İsteğe bağlı entegrasyonlar. Hepsi varsayılan olarak kapalıdır; arayüz yalnızca ayar
anahtarlarını yazar ve `Integrations` eylemlerini çağırır.

- ListenBrainz scrobble ("çalıyor" + dinleme tamamlanınca `single`, çevrimdışıyken `import` grupları)
- Last.fm scrobble (yalnızca kullanıcı kendi API anahtarını/gizli anahtarını girerse)
- Discord Rich Presence (yerel IPC borusu; Discord uygulama kimliği ayardan gelir)

## Bağlama (flowy-app)

`Integrations::start(store)` bir kez başlatılır, çekirdek olay döngüsünde her olay
`integrations.feed(&ev)` ile beslenir; `Drop` Discord etkinliğini temizler.
Ağ çağrısı yapan eylemler (`set_listenbrainz_token`, `lastfm_begin_auth`,
`lastfm_finish_auth`) UI iş parçacığında çağrılmamalıdır.

## Ayar anahtarları (`flowy_integrations::keys`)

| Anahtar | Tür | Varsayılan |
|---|---|---|
| `scrobble.listenbrainz.enabled` | bool | false |
| `scrobble.lastfm.enabled` | bool | false |
| `scrobble.lastfm.api_key` | string (`set_lastfm_credentials` yazar) | boş |
| `discord.enabled` | bool | false |
| `discord.app_id` | string, yalnızca rakam | boş = kapalı |
| `discord.show_when_paused` | bool | false |

Ayar değişince `Integrations::refresh()` çağrılırsa anında uygulanır (yoksa en geç ~2 sn).

## Gizli değerler

Yalnızca işletim sistemi anahtar deposunda (servis `Flowy`): `listenbrainz` (kullanıcı
belirteci), `lastfm-secret` (kullanıcının gizli anahtarı), `lastfm-session`. Uygulamada
gömülü sır yoktur; günlüklere yazılmaz. HTTPS yalnızca `api.listenbrainz.org` ve
`ws.audioscrobbler.com` konaklarına gider.

## Last.fm

Last.fm anahtarı kullanıcıya özeldir: kullanıcı https://www.last.fm/api/account/create
adresinden kendi uygulamasını oluşturur, API anahtarı + gizli anahtarı girer
(`set_lastfm_credentials`). Sonra `lastfm_begin_auth()` (auth.getToken) bir adres döndürür;
arayüz bunu tarayıcıda açar, kullanıcı onaylayınca `lastfm_finish_auth(token)`
(auth.getSession) oturumu kaydeder. Anahtar girilmeden durum "yapılandırılmadı"dır.

İmza: `api_sig = md5(ad+değer çiftleri ada göre sıralı, format/callback hariç + gizli anahtar)`.
Test vektörü (`lastfm.rs`): `api_keyxxxxxxxxxxxxxxxxmethodauth.getSessiontokenyyyyyyyy` +
`mysecret` -> `04d99a46ed99a0217e7c90e4f5f0ed30` (Python `hashlib.md5` ile bağımsız hesap).

## Discord uygulama kimliği nasıl alınır (bakımcı)

1. https://discord.com/developers/applications adresinde "New Application" oluşturun.
   **Uygulama adı "Flowy" olmalı**: Discord etkinlik türü 2 (Dinliyor) için "Flowy dinliyor"
   gibi gösterir.
2. "General Information" sayfasındaki **Application ID** değerini kopyalayın (rakamlardan oluşur).
3. Bu değer sır değildir; sürümle birlikte varsayılan olarak gönderilecekse arayüz
   `discord.app_id` ayarını bu değerle doldurabilir. Boş bırakılırsa özellik kapalıdır.
4. Kapak görseli olarak https adresi kullanılır (Discord dış adresleri medya vekiliyle
   kabul eder); https olmayan adresler gönderilmez.

Protokol: `\\.\pipe\discord-ipc-0..9` (Unix: `discord-ipc-N` soketi). Çerçeve =
`u32 LE işlem kodu | u32 LE uzunluk | JSON`; el sıkışma `{"v":1,"client_id":...}`, ardından
`SET_ACTIVITY`. Discord kapalıysa 5 sn'den 60 sn'ye artan geri çekilmeyle yeniden denenir;
etkinlik istekleri en az 4 sn arayla gider; duraklatmada (ayara göre) ve çıkışta temizlenir.
Zaman damgaları saniye cinsindendir.

## Scrobble kuralı

Sağlayıcıların resmi kuralı: parça 30 sn'den uzun VE yarısı ya da 4 dakika (hangisi önce)
dinlenmiş olmalı (süre bilinmiyorsa 4 dk). Bu kural yalnızca scrobble içindir
(`tracker::scrobble_complete`); yerel geçmiş kuralı (`flowy_core::listen_complete`,
>=30 sn veya >=%50) ayrıdır ve değişmez.

## Kuyruk

`flowy-store` `scrobble_queue` tablosu (göç 4): en çok 10 000 satır (iki sağlayıcı
açıkken her dinleme 2 satır olduğundan etkin sınır 5 000 dinleme; aşılırsa en eski silinir),
50'lik gruplar. Her satır hesabı kararlı KULLANICI ADIYLA (ListenBrainz `validate-token` kullanıcı adı,
Last.fm oturum kullanıcı adı; ayarlarda `scrobble.*.user`) taşır. Aynı kullanıcı için
yeni belirteç/oturum girmek kuyruğu korur; yalnızca FARKLI kullanıcı bağlanınca veya açık
`clear_*` çağrılınca eski satırlar silinir. Anahtar deposu okuma hatası geçicidir: kimlik
bilgileri ve kuyruk korunur. Başarısızlıkta 30 sn * 2^deneme (en çok 6 saat) geri
çekilme uygulanır ve sağlayıcının kalan kuyruğu da aynı süre ertelenir. Kimlik reddedilirse
(401, Last.fm 4/9/10/13/26) gönderim durur ama yeni dinlemeler kuyruğa girmeye devam eder.
Kalıcı ret (400) alan grup ikiye bölünerek bulunur, yalnızca kötü kayıt atılır (günlüğe
sadece sağlayıcı adı yazılır; tek kötü kayıtta ~2·log2 n istek, en kötü durumda 2n-1).
Bir boşaltma turu en çok 15 istek / 15 sn sürer, kalanı birkaç sn sonraki tura kalır
(Discord ve olaylar bloklanmaz). Üst üste 5 ret ve hiç başarı yoksa sağlayıcı 1 saat
ertelenir (bellekte; satır silinmez, yeni dinlemeler kuyruğa girmeye devam eder).
Boşaltma, bekleyen bir mesaj varsa bir istekten sonra durur; sonraki tur turun bitişinden
~2 sn (bütçe dolduysa) ya da 30 sn sonradır. `listened_at` olayın gerçek zamanından gelir.
Anahtar deposu okunamazsa dinlemeler ayardaki kullanıcı adı altında kuyruğa girer ve 5 sn'de
bir yeniden denenir.

ListenBrainz hız sınırı: istekler arası en az 1 sn; `X-RateLimit-Remaining: 0` ve 429'da
`X-RateLimit-Reset-In`/`Retry-After` uygulanır (10 sn'den uzun beklemeler uyumadan ertelenir).

## Durum (`status()`)

Bellekteki anlık görüntüyü okur (ağ/anahtar deposu/SQL yok); UI iş parçacığında çağrılabilir.
Motor iş parçacığı onu ~2 sn'de bir ve `refresh()` sonrası yeniler.

## Kapanış ve sürüm geri alma

- `Drop` en çok ~2 sn bekler; motor o anda ağ isteğindeyse Discord temizliği gönderilemeyebilir
  (süreç çıkınca boru kapanır, Discord etkinliği kendisi siler). Gönderilmiş ama silinememiş
  bir grup sonraki açılışta aynı `listened_at` ile yeniden gider; sağlayıcılar tekilleştirir.
- Göç 4 `PRAGMA user_version=4` yazar (3. göç `onbellek` dalına ayrılmış yer tutucudur). Daha eski bir Flowy sürümüne dönülürse veritabanını
  "daha yeni sürüm" diye açmaz. Geri alma: `DROP TABLE scrobble_queue; PRAGMA user_version=3;`
  (önce veritabanı yedeği alın). Birleştirmede başka bir dal da 4. göçü de eklediyse numaralar
  yeniden sıralanmalıdır.
- Discord: takılı/yanıtsız boru 5 sn sonra bırakılır ve geri çekilmeyle yeniden bağlanılır.
  Unix'te `/tmp` kasıtlı olarak denenmez (başka kullanıcıların soketi taklit edebilir).
