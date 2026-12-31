# Sinema özel arka planı

## Status

Kısmi: özellik ve testler eklendi, ancak `python scripts/i18n-extract.py --check` katalogları güncel bulmadı. Cargo testleri kullanıcı talimatı gereği çalıştırılmadı. Bu nedenle i18n doğrulaması ve Cargo doğrulaması kalan işlerdir.

## Dosya bazında değişiklikler

- `crates/flowy-app/src/sinema_background.rs`: Seçilen resmi boyut ve piksel sınırlarından sonra arka plan iş parçacığında çözer, uzun kenarı en çok 1920 piksele indirir ve uygulama veri klasöründe sabit bir PNG adıyla saklar. Kaynak dosya yolu saklanmaz. Geri yükleme, kaldırma ve hatalı/büyük girdi testleri eklendi.
- `crates/flowy-app/src/pages/controller.rs`: Mevcut dosya seçiciyi kullanarak resmi seçme, yükleme, açılışta geri yükleme ve kaldırma akışlarını bağlar; hataları mevcut toast biçiminde gösterir.
- `crates/flowy-app/src/sinema.rs`: Özel resim kaldırıldığında arka planın şarkı kapağına döndüğünü sınayan test eklendi.
- `crates/flowy-app/src/lib.rs`: Yeni modül kaydedildi.
- `crates/flowy-app/ui/themes/sinema/perde.slint`: Özel görseli tam pencere arka planında kullanır; kapak gösterimleri değişmeden kalır.
- `crates/flowy-app/ui/pages/settings.slint`: Yalnız Sinema seçiliyken tek görsel seçme/kaldırma ayarı gösterilir.
- `crates/flowy-app/ui/theme.slint`, `crates/flowy-app/src/display_prefs.rs`, `crates/flowy-app/src/prefs.rs`: Ayarın görünürlüğü ve arama kaydı eklendi.
- `crates/flowy-app/lang/flowy.pot` ve `crates/flowy-app/lang/{tr,en,es,fr,de,ja,pt-BR,ru}/LC_MESSAGES/flowy-app.po`: Yeni metinler ve çeviriler eklendi.

## Kararlar

- Mevcut masaüstü ve telefon dosya seçici yolları yeniden kullanıldı.
- Kaynak dosyanın yolu veya kendisi saklanmaz; doğrulanıp yeniden kodlanan kopya uygulama veri klasöründe tutulur.
- Mevcut Sinema koyulaştırması korunur; özel resim yalnızca tam pencere arka planını değiştirir.

## Kalan işler

- i18n denetimi tüm katalogları güncel bulmadı; katalog farkının kaynağını bulup doğrulamayı temiz geçirmek gerekiyor.
- Cargo derleme ve testleri koordinatör çalıştırmalı.
