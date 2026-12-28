i-slint-renderer-skia 1.19.1 (crates.io) kopyası. Değişen tek dosya `opengl_surface.rs` (27 Aralık 2026),
üç ek:

1. Windows'ta `ContextOptions::internal_multisample_count = 0`. Skia küçük içbükey yolları, çizgi (stroke)
   simgelerini ve döndürülmüş yuvarlak kırpmaları 4x MSAA'lı bir atlasa çizip oradan örnekler. Radeon
   RX 6600 kullanan birinde tam bu şekiller çizilmedi (oynat, tekrar, kapat, geri/ileri, üzerine gelinen
   kapak). Ayar atlası kapatır; Skia aynı şekilleri MSAA'sız yollarla ve yazılım maskesiyle çizer. Slint aynı
   ayarı Vivante kartları için kullanıyor (slint PR 13906 ve 14059); Skia da Intel kartlarda MSAA'yı
   varsayılan olarak, Direct3D'de ise atlası "Radeon hatası" (skbug.com/40044606) yüzünden kapatır.
   Nedenin atlas olduğu o bilgisayarda doğrulanmadı.
2. GL_VENDOR, GL_RENDERER, GL_VERSION, pencere örnek sayısı, stencil biti ve atlas örnek sayısı süreç
   başına bir kez stderr'e yazılır; uygulama stderr'i `logs/flowy.log` dosyasına aktarır. Uygulamada
   `set_rendering_notifier` kullanılmadı: bildirici varken Slint kısmi çizimi kapatır.
3. Ayarlar ekranında olmayan iki tanı bayrağı (yalnız OpenGL çiziminde etkili):
   - `--skia-msaa-atlas`: 1. eki kapatır, Skia'nın varsayılan davranışına döner (hatayı geri getirme denemesi).
   - `--gl-single-sample`: pencere yapılandırmasında en az örnekli olanı seçer (Slint saydamlığı öne
     koyar). Yalnız günlükte `window samples` 1'den büyükse fark eder.

Android (FemtoVG) ve yazılım çizimi bu dosyayı kullanmaz.

Slint yükseltilirken: `[patch.crates-io]` yalnız aynı sürümde geçerlidir. Yeni sürümü kopyala, ekleri yeniden
uygula ve `Cargo.lock` içinde `i-slint-renderer-skia` kaydında `source` satırı olmadığını doğrula.
Lisans: `LICENSES/` ve dosya başlıkları olduğu gibi durur; Flowy, GPL-3.0 seçeneğini kullanır.
