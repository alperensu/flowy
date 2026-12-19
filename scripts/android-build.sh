#!/usr/bin/env bash
# Flowy Android hata ayıklama APK'sı (x86_64, hata ayıklama anahtarıyla imzalı).
# Kullanım (Git Bash, depo kökünden): bash scripts/android-build.sh
set -euo pipefail
cd "$(dirname "$0")/.."
source scripts/android-env.sh
export JAVA_HOME="${FLOWY_JDK17:-C:/Program Files/Eclipse Adoptium/jdk-17.0.21.10002-hotspot}"
export PATH="$JAVA_HOME/bin:$PATH"
cargo ndk -t x86_64 -P 26 -o android/app/src/main/jniLibs build -p flowy-android
printf 'sdk.dir=%s\n' "$ANDROID_HOME" > android/local.properties
(cd android && ./gradlew --no-daemon assembleDebug)
echo "APK: android/app/build/outputs/apk/debug/app-debug.apk"
