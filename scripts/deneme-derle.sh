#!/usr/bin/env bash
# Deneme sürümü: kurulu Flowy'den ayrı klasör, ayrı oturum, telefonda ayrı uygulama.
# Kullanım (Git Bash, depo kökünden): bash scripts/deneme-derle.sh <çıktı klasörü>
# Yayın değildir: APK herkeste aynı olan Android hata ayıklama anahtarıyla imzalanır.
set -euo pipefail
cd "$(dirname "$0")/.."
out=${1:?çıktı klasörü}
mkdir -p "$out"
export FLOWY_DENEME=1
target=${CARGO_TARGET_DIR:-target}
cargo build --locked --release -p flowy-app --features theme-preview
cp "$target/release/flowy-app.exe" "$out/Flowy-Deneme.exe"
export FLOWY_ANDROID_KEYSTORE="${HOME}/.android/debug.keystore" FLOWY_ANDROID_KEYSTORE_PASSWORD=android
export FLOWY_ANDROID_KEY_ALIAS=androiddebugkey FLOWY_ANDROID_KEY_PASSWORD=android
source scripts/android-env.sh
export JAVA_HOME="${FLOWY_JDK17:-C:/Program Files/Eclipse Adoptium/jdk-17.0.21.10002-hotspot}"
export PATH="$JAVA_HOME/bin:$PATH"
rm -rf android/app/src/main/jniLibs/arm64-v8a android/app/src/main/jniLibs/x86_64
cargo ndk -t arm64-v8a -t x86_64 -P 26 -o android/app/src/main/jniLibs build --locked --release -p flowy-android --features flowy-app/theme-preview
printf 'sdk.dir=%s\n' "$ANDROID_HOME" > android/local.properties
(cd android && ./gradlew --no-daemon assembleRelease)
cp android/app/build/outputs/apk/release/*arm64*.apk "$out/Flowy-Deneme.apk"
cp android/app/build/outputs/apk/release/*x86_64*.apk "$out/Flowy-Deneme-emulator.apk"
ls -la "$out"
echo "== BITTI"
