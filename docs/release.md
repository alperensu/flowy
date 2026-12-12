# Sürüm çıkarma

Bu belge Flowy sürüm dosyalarının nasıl üretildiğini, güncelleme imza anahtarının nasıl saklandığını ve nasıl döndürüleceğini anlatır.

## Gerekenler (bir kez)

- Rust (MSVC araç zinciri) ve Visual Studio Build Tools. Build Tools içinde C++ iş yükü ve `VC\Redist\MSVC\<sürüm>\x64\Microsoft.VC14x.CRT` klasörü olmalı.
- `cargo install cargo-packager --locked` (0.11.8 ile denendi). İlk paketlemede NSIS 3.09 ve `nsis_tauri_utils` eklentisini GitHub'dan indirir.
- Güncelleme imza anahtarı (aşağıda "Anahtar").

## Sürüm adımları

1. `Cargo.toml` içinde `[workspace.package] version` değerini yükseltin, örneğin `0.2.0`. Bu değer şu yerlere geçer:
   - exe sürüm bilgisi (`build.rs`, `CARGO_PKG_VERSION`);
   - kurulum dosyasının adı ve sürüm bilgisi;
   - Git etiketi (`v0.2.0`).

   Ön sürüm ekleri (`-beta`, `+build`) kullanmayın; güncelleyici bunları yok sayar.
2. Değişiklikleri commit edin. Betik, commit edilmemiş değişiklik varsa uyarır.
3. Tek komutla derleyin, paketleyin ve imzalayın:

   ```powershell
   powershell -ExecutionPolicy Bypass -File scripts\release\build-release.ps1
   ```

   Betiğin yaptıkları:
   - `cargo build --locked --release -p flowy-app` çalıştırır; exe'deki sürüm bilgisini Cargo sürümüyle karşılaştırır.
   - `target\flowy-dist\stage` klasörünü hazırlar:
     - `Flowy.exe`;
     - Visual C++ çalışma zamanı DLL'leri: `msvcp140.dll`, `vcruntime140.dll`, `vcruntime140_1.dll`. Skia C++ çalışma zamanına bağlıdır; DLL'ler exe'nin yanına konduğu için kullanıcının ayrıca VC++ Redistributable kurması gerekmez.
   - `cargo packager` ile NSIS kurulum dosyasını üretir:
     - kullanıcı başına kurar (`installMode: currentUser`), UAC istemez;
     - ürün adı `Flowy`;
     - diller Türkçe ve İngilizce: sistem dili bunlardan biriyse o kullanılır, değilse listedeki ilk dil (Türkçe);
     - simge `assets/brand/icon/flowy.ico`.
   - `Flowy_<sürüm>_x64-portable.zip` dosyasını üretir. İçinde `Flowy\` klasörü var: exe, DLL'ler ve boş `flowy-portable` işaret dosyası.
   - `sign-update.ps1` ile kurulum dosyasını imzalar ve imzayı depodaki açık anahtarla doğrular.
   - `SHA256SUMS.txt` dosyasını yazar ve özetleri gösterir.

   Çıktı klasörü `dist\<sürüm>\` (git dışı):
   - `Flowy_<sürüm>_x64-setup.exe`
   - `Flowy_<sürüm>_x64-setup.exe.sig`
   - `Flowy_<sürüm>_x64-portable.zip`
   - `SHA256SUMS.txt`
4. GitHub'da `v<sürüm>` etiketiyle bir sürüm açın ve dört dosyayı yükleyin. Taslak ya da ön sürüm olarak işaretlemeyin; güncelleyici yalnız yayımlanmış son sürümü görür. Sürüm notlarına SHA-256 özetlerini ekleyin.

Dosya adları sabittir. Güncelleyici kurulum dosyasını `Flowy_<sürüm>_x64-setup.exe` adıyla, imzasını da aynı adın sonuna `.sig` eklenmiş haliyle arar.

## Kurulumun bilinen davranışı

Aşağıdaki değerler 0.1.0'ın gerçek bir kurulumunda gözlendi (cargo-packager 0.11.8).

- **Kurulum dizini:** `%LOCALAPPDATA%\Flowy` (exe adı `Flowy.exe`). Uygulamanın önbellek klasörleri (`images\`, `ytmusic\`) de bu dizinde. Kaldırıcı yalnız kendi kurduğu dosyaları siler ve dizini özyinelemesiz kaldırmayı dener, bu yüzden önbellekler silinmez.
- **Kaldırma kaydı:** `HKCU\Software\Microsoft\Windows\CurrentVersion\Uninstall\Flowy`. `InstallLocation` değeri tırnaklı yazılır, ör. `"C:\Users\<ad>\AppData\Local\Flowy"`. Bu değerler `crates/flowy-update/src/portable.rs` içindeki `UNINSTALL_KEY` ve `DEFAULT_INSTALL_DIR` sabitleriyle aynı.
- **Kaldırma sonrası kalan anahtar:** `HKCU\Software\Flowy\Flowy` (varsayılan değer kurulum dizini). Kaldırıcı bu anahtarı silmez; cargo-packager şablonunun davranışı bu. Yeniden kurulumda aynı dizini önermek için kullanılır.
- **Kısayollar:** Başlat menüsünde `Flowy\Flowy.lnk` ve masaüstünde `Flowy.lnk` oluşur (sessiz kurulumda da); kaldırıcı ikisini de siler.
- **Sessiz kurulum ve kaldırma:** iki bayrak da denendi; çıkış kodu 0, kayıt ve dosyalar oluştu ve kaldırıldı. Var olan kurulumun üstüne `/S` ve `/P` ile yeniden kurulum da 0 koduyla bitti; kayıt ve dosyalar yerinde kaldı.
  - `/S`: tamamen sessiz.
  - `/P`: pasif; yalnız ilerleme penceresi görünür, soru sorulmaz.
- **Çalışan uygulama (şablondan okundu, denenmedi):** kurulum, çalışan `Flowy.exe` sürecini sessiz ve pasif kipte sormadan kapatır. Güncelleme yardımcısı `flowy-guncelleyici.exe` adında bir kopyadan çalıştığı için kapatılmaz.

## Anahtar

Güncellemeler minisign (Ed25519) ile imzalanır. Açık anahtar `crates/flowy-update/keys/flowy-update.pub` dosyasındadır ve uygulamaya derleme sırasında gömülür (`EMBEDDED_PUBLIC_KEYS`). Gizli anahtar depo dışında durur:

```
%USERPROFILE%\.flowy-release\flowy-update.key
```

- **Klasör izni:** `gen-update-key.ps1` klasörün kalıtımını kapatır ve erişimi yalnız geçerli kullanıcıya verir (`icacls /inheritance:r`).
- **Parola:** gizli anahtar parolayla (minisign scrypt) şifrelidir. Parola Bitwarden'da şu kayıtta durur: `Beyin · Flowy · Güncelleme imza anahtarı`, giriş parolası alanı. Ad birebir aynı olmalıdır. Parola en az 20 karakter olmalı.
- **İmzalama:** `sign-update.ps1` (ve onu çağıran `build-release.ps1`) önce anahtarın şifreli olup olmadığına dosya başlığından bakar:
  - Şifreliyse parolayı yerel Bitwarden sunucusundan (`bw serve`, `http://127.0.0.1:8087`) okur. Kayıt adı birebir eşleşmeli ve tam olarak bir kayıt bulunmalı.
  - Parola yalnız o `flowy-sign` alt sürecinin ortamına `FLOWY_UPDATE_KEY_PASSWORD` olarak konur, sonra silinir. Ekrana ya da loga yazılmaz; `setx` kullanmayın.
  - Bitwarden kapalı ya da kilitliyse betik durur: "Bitwarden kapalı ya da kilitli: kilidi aç, `bw serve --hostname 127.0.0.1` çalıştır."
  - Oturumda `FLOWY_UPDATE_KEY_PASSWORD` önceden varsa Bitwarden yerine o kullanılır (alınır ve oturumdan silinir).
  - Şifresiz anahtarla (eski kurulum) Bitwarden gerekmez.
- **Şifresiz anahtarı şifreleme (bir kez):** ilk anahtar etkileşimsiz oturumda parolasız üretilmişti. Şifrelemek için:
  1. Bitwarden'da yukarıdaki kaydı oluşturun; parola alanına en az 20 karakterlik rastgele bir parola koyun.
  2. Kasanın kilidini açın ve `bw serve --hostname 127.0.0.1` çalıştırın.
  3. `powershell -ExecutionPolicy Bypass -File scripts\release\rekey-update-key.ps1` çalıştırın. Betik parolayı Bitwarden'dan alır ve yalnız alt sürece `FLOWY_UPDATE_KEY_NEW_PASSWORD` olarak verir. `flowy-sign rekey` şu sırayla çalışır:
     1. Anahtarı şifreleyip aynı klasörde geçici bir dosyaya yazar. Dosyayı parolayla geri yükler ve depodaki **değişmemiş** açık anahtarla imza + doğrulama dener.
     2. Eski şifresiz dosyayı `flowy-update.key.old` adına taşır.
     3. Şifreli dosyayı `flowy-update.key` yerine koyar. Bu başarısız olursa şifreli geçici dosya silinmez (`.rekey-*.tmp`) ve `.old` geri yerine konur.
     4. Yerine konan dosyayı diskten parolayla yeniden yükler ve imza + doğrulamayı tekrarlar. Başarısız olursa yeni dosya `flowy-update.key.rekey-failed` adına taşınır ve `.old` geri konur.
     5. Ancak bundan sonra `.old` dosyasını sıfırlarla ezip siler.

     Şifresiz yedek (`.bak`) bırakılmaz. SSD ve günlüklü dosya sistemlerinde sıfırlama en iyi çaba düzeyindedir.

     Hata iletisi anahtarın nerede olduğunu açıkça söyler. Önceki bir denemeden kalan `.old` dosyası varsa betik başlamaz. O dosyada şifresiz anahtar olabilir; elle inceleyin.
  4. Şifreli `flowy-update.key` dosyasını aynı Bitwarden kaydına **ek** olarak yükleyin.
  5. Bir sonraki `build-release.ps1` çalıştırmasında imzanın Bitwarden'dan alınan parolayla atıldığını görün.
- **Yedek:** parola ve şifreli anahtar dosyası aynı Bitwarden kaydında durur. İkisinden biri kaybolursa kurulu sürümler bir daha otomatik güncellenemez. Anahtar dosyasını depoya, sohbete, sorun kaydına ya da bulut klasörüne koymayın.
- **Geri yükleme (yeni bilgisayar):**
  1. Bitwarden kaydındaki ekten `flowy-update.key` dosyasını indirin.
  2. Dosyayı `%USERPROFILE%\.flowy-release\` klasörüne koyun.
  3. Klasör iznini daraltın:

     ```
     icacls %USERPROFILE%\.flowy-release /inheritance:r /grant:r "%USERNAME%:(OI)(CI)F"
     ```
  4. `bw serve` açıkken `build-release.ps1` çalıştırın. İmza adımı anahtarı depodaki açık anahtarla doğrular; anahtar uyuşmazsa durur.
- **Sızıntı denetimi:** `.gitleaks.toml` minisign gizli anahtar biçimini yakalayan bir kural ekler. Yalnız 1083644 commit'indeki iptal edilmiş test anahtarı (dosya + commit birlikte) muaftır. Push öncesi şu komutu çalıştırın:

  ```
  gitleaks git --redact .
  ```

### Anahtarı döndürme

Ayrıntılı açıklama `crates/flowy-update/src/keys.rs` dosyasının başında.

1. Yeni anahtar çiftini farklı bir yola üretin:

   ```powershell
   scripts\release\gen-update-key.ps1 -SecretKeyPath $env:USERPROFILE\.flowy-release\flowy-update-2.key -PublicKeyPath crates\flowy-update\keys\flowy-update-2.pub
   ```

   Parolalı anahtar için `-Unencrypted` vermeyin; betik parolayı iki kez sorar. Yeni parolayı ve anahtar dosyasını ayrı bir Bitwarden kaydına koyun; `sign-update.ps1` yalnız yukarıdaki kayıt adını okur, yeni anahtarla imzalarken parolayı `FLOWY_UPDATE_KEY_PASSWORD` ile verin ya da kaydı güncelleyin.
2. `keys.rs` içinde `EMBEDDED_PUBLIC_KEYS` dizisine ikinci bir `include_str!("../keys/flowy-update-2.pub")` girdisi ekleyin.
3. Bu sürümü **eski** anahtarla imzalayıp yayımlayın. Böylece kurulu sürümler iki anahtara da güvenir. İmza ile anahtar, minisign anahtar kimliğiyle eşleştirilir.
4. Kullanıcıların çoğu bu sürüme geçince sonraki sürümleri yeni anahtarla imzalayın: `sign-update.ps1 -SecretKeyPath ...flowy-update-2.key -PublicKeyPath ...flowy-update-2.pub`.
5. Daha sonra eski girdiyi `EMBEDDED_PUBLIC_KEYS` dizisinden çıkarın.

**Anahtar ele geçirildiyse:**

- Açık anahtar satırını `keys.rs` içindeki `REVOKED_PUBLIC_KEYS` dizisine ve `scripts/release/_common.ps1` içindeki `$RevokedKeys` listesine ekleyin. Bundan sonra yapılan derlemeler bu anahtarı reddeder.
- Kurulu eski sürümler ele geçirilen anahtara güvenmeyi sürdürür. Kullanıcılara yeni sürümü elle indirmelerini duyurun.
