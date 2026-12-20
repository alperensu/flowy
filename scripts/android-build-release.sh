#!/usr/bin/env bash
# Flowy Android sürüm APK'ları (arm64-v8a ve x86_64, ayrı ayrı imzalı).
# Kullanım (Git Bash, depo kökünden):
#   export FLOWY_ANDROID_KEYSTORE=<anahtar dosyası yolu>
#   export FLOWY_ANDROID_KEYSTORE_PASSWORD=... FLOWY_ANDROID_KEY_ALIAS=... FLOWY_ANDROID_KEY_PASSWORD=...
#   bash scripts/android-build-release.sh
# Anahtar ve parolalar yalnız ortam değişkenlerinden okunur; depoya ve çıktıya yazılmaz.
set -euo pipefail
cd "$(dirname "$0")/.."

missing=()
for v in FLOWY_ANDROID_KEYSTORE FLOWY_ANDROID_KEYSTORE_PASSWORD FLOWY_ANDROID_KEY_ALIAS FLOWY_ANDROID_KEY_PASSWORD; do
  [ -n "${!v:-}" ] || missing+=("$v")
done
if [ ${#missing[@]} -gt 0 ]; then
  echo "HATA: sürüm imzası için şu ortam değişkenleri tanımlı olmalı: ${missing[*]}" >&2
  exit 1
fi
[ -f "$FLOWY_ANDROID_KEYSTORE" ] || { echo "HATA: FLOWY_ANDROID_KEYSTORE dosyası bulunamadı." >&2; exit 1; }

# versionName ve versionCode birlikte artırılmış mı (derlemeden önce, çevrimdışı).
bash scripts/android-version-guard.sh

source scripts/android-env.sh
export JAVA_HOME="${FLOWY_JDK17:-C:/Program Files/Eclipse Adoptium/jdk-17.0.21.10002-hotspot}"
export PATH="$JAVA_HOME/bin:$PATH"

# Eski ABI çıktıları karışmasın.
rm -rf android/app/src/main/jniLibs/arm64-v8a android/app/src/main/jniLibs/x86_64
cargo ndk -t arm64-v8a -t x86_64 -P 26 -o android/app/src/main/jniLibs build --release -p flowy-android
printf 'sdk.dir=%s\n' "$ANDROID_HOME" > android/local.properties
(cd android && ./gradlew --no-daemon assembleRelease)

out=android/app/build/outputs/apk/release
echo "APK'lar:"; ls -1 "$out"/*.apk
# Windows'ta apksigner bir .bat dosyasıdır.
signer=apksigner; command -v apksigner >/dev/null 2>&1 || signer=apksigner.bat
for apk in "$out"/*.apk; do
  echo "== $apk"
  "$signer" verify --verbose "$apk" | head -4
done
