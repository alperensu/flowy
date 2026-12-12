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
`clear_*` çağrılınca eski satırlar silinir. `listened_at` olayın gerçek zamanından gelir.

### Gönderim iş parçacıkları

Motor iş parçacığı (olaylar, Discord, ayarlar) HİÇ HTTP beklemez: tamamlanan dinlemeyi
kuyruğa yazar ve ilgili göndericiyi uyandırır. Her sağlayıcının (ListenBrainz, Last.fm)
kendi gönderici iş parçacığı vardır; HTTP istemcisinin ve gönderimin sahibi odur, kuyruğu
SQLite'tan kendi bağlantısıyla okur (`Store::reopen`; bellek içi veritabanında paylaşılan
tutamaç) ve motordan yalnızca kısa denetim mesajları alır (hedef = hesap + kimlik bilgisi tek
anlık görüntü, "çalıyor", uyan, kapan). 100 ms'lik konum olayları göndericiye hiç ulaşmaz;
bu yüzden gönderimi aç bırakamaz ya da kesemez.

- Hız: istekler arası en az 1 sn (iki sağlayıcı için de). ListenBrainz'te
  `X-RateLimit-Remaining: 0` ve 429'da `X-RateLimit-Reset-In`/`Retry-After` uygulanır;
  gönderici bu beklemeleri uyumadan (mesaj beklerken) yapar.
- "Çalıyor" bildirimi en son gelen geçerlidir ve sıradaki kuyruk grubundan önce gider
  (60 sn'den eskiyse atılır; ağ hatasından sonra 30 sn atlanır).
- Geçici hata: 30 sn * 2^deneme (en çok 6 saat) geri çekilme; sağlayıcının kalan kuyruğu da
  aynı süre ertelenir (satırlara yazılır).
- Kimlik reddedilirse (401, Last.fm 4/9/10/13/26) gönderim durur ama yeni dinlemeler kuyruğa
  girmeye devam eder.
- Kalıcı ret (400): grup yarıya bölünerek kötü kayıt bulunur, yalnızca o atılır (günlüğe sadece
  sağlayıcı adı yazılır). Bölme durumu göndericidedir ve hiçbir olay onu kesmez; her ret grubu
  küçültür, her başarı satır siler: ilerleme kesindir (tek kötü kayıtta ~2·log2 n istek).
- Arada hiç başarı olmadan üst üste 5 tekli ret: sorun sistematiktir, sağlayıcı 1 saat
  ertelenir. Erteleme satırlara yazılır (yeniden başlatma atlatmaz); satır silinmez, yeni
  dinlemeler kuyruğa girmeye devam eder. Hesap değişince bölme/erteleme durumu sıfırlanır.

### Anahtar deposu okuma hataları

Okuma hatası kaydın yok olduğu anlamına gelmez: kimlik bilgileri ve kuyruk korunur,
dinlemeler ayardaki kullanıcı adı altında kuyruğa girer. Belirteç/oturum ve kullanıcı adı tek
kilit altında birlikte yazılır ve okunur.

- Geçici hata (Windows'ta her hata; Linux'ta servis hatası): 5 sn'den başlayıp ikiye katlanan,
  en çok 10 dk aralıkla yeniden okunur; başarı ya da `refresh()` sıfırlar.
- Ret/kilit (macOS'ta her hata, çünkü "Reddet" yanıtı koddan ayırt edilemez; Linux'ta
  kapatılan istem/kilitli koleksiyon): yeniden okumak işletim sistemi istemini yeniden
  açabileceğinden zamanlı yeniden deneme YAPILMAZ. Kullanıcı ayarlardan bir işlem yapınca
  (`refresh()`/`set_*`/`clear_*`) bir kez yeniden okunur. Durum iletisi "Anahtar deposuna
  erişim reddedildi; ayarlardan yeniden deneyin" olur.

## Durum (`status()`)

Bellekteki anlık görüntüyü okur (ağ/anahtar deposu/SQL yok); UI iş parçacığında çağrılabilir.
Motor iş parçacığı onu ~2 sn'de bir ve `refresh()` sonrası yeniler.

## Kapanış ve sürüm geri alma

- `Drop` en çok ~2 sn bekler: motor göndericilere ve Discord'a kapan der, hepsini birlikte en
  çok 1,5 sn bekler. Ağ isteğinde takılı bir gönderici bırakılır (süreç çıkınca biter).
  Gönderilmiş ama silinememiş bir grup sonraki açılışta aynı `listened_at` ile yeniden gider;
  sağlayıcılar tekilleştirir.
- Göç 4 `PRAGMA user_version=4` yazar (3. göç `onbellek` dalına ayrılmış yer tutucudur). Daha eski bir Flowy sürümüne dönülürse veritabanını
  "daha yeni sürüm" diye açmaz. Geri alma: `DROP TABLE scrobble_queue; PRAGMA user_version=3;`
  (önce veritabanı yedeği alın). Birleştirmede başka bir dal da 4. göçü de eklediyse numaralar
  yeniden sıralanmalıdır.
- Discord: takılı/yanıtsız boru 5 sn sonra bırakılır ve geri çekilmeyle yeniden bağlanılır.
  Unix'te `/tmp` kasıtlı olarak denenmez (başka kullanıcıların soketi taklit edebilir).
