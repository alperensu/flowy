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

## Kuyruk

`flowy-store` `scrobble_queue` tablosu (göç 3): en çok 10 000 kayıt (aşılırsa en eski silinir),
50'lik gruplar, başarısızlıkta 30 sn * 2^deneme (en çok 6 saat) geri çekilme, sağlayıcı
reddederse (401) kimlik bilgisi yeniden girilene kadar durur; bağlantı kesilince o
sağlayıcının kuyruğu silinir.
