#!/usr/bin/env bash
# Sürüm koruması: versionName ve versionCode birlikte artırılmış mı (çevrimdışı çalışır).
# Uygulama içi güncelleyici sürüm adına (android.<N>), Android ise versionCode'a bakar; biri
# unutulursa tüm kullanıcılar güncellemeyi indirip "yüklü sürümden yeni değil" ile reddeder.
# Kural: versionName "<X.Y.Z>-android.<N>"; yeni sürümde versionCode son yayımlanan etiketin
# versionCode'undan büyük (her sürümde +1); aynı sürümü yeniden derlerken versionCode aynı kalır.
# Son yayımlanan sürüm yerel git etiketlerinden (v*-android.*) okunur; ağ yalnız etiket çekmek için
# denenir, yoksa yerel etiketlerle devam edilir.
set -euo pipefail
cd "$(dirname "$0")/.."
gradle=android/app/build.gradle.kts
field() { tr -d '\r' | grep -E "^\s*$1 *=" | head -1 | sed -E 's/^[^=]*= *"?([^"]*)"?.*/\1/'; }

name=$(field versionName < "$gradle")
code=$(field versionCode < "$gradle")
[[ "$name" =~ ^[0-9]+\.[0-9]+\.[0-9]+-android\.[0-9]+$ ]] \
  || { echo "HATA: versionName '$name' biçimi <X.Y.Z>-android.<N> olmalı." >&2; exit 1; }
[[ "$code" =~ ^[0-9]+$ ]] || { echo "HATA: versionCode '$code' okunamadı." >&2; exit 1; }

git fetch --tags --quiet 2>/dev/null || true
latest=$(git tag -l 'v*-android.*' | sed 's/^v//' | sort -V | tail -1)
if [ -z "$latest" ]; then
  echo "Sürüm koruması: önceki Android etiketi yok; $name ($code) kabul edildi."
  exit 0
fi
prev=$(git show "v$latest:$gradle" 2>/dev/null | field versionCode) \
  || { echo "HATA: v$latest etiketinde $gradle okunamadı." >&2; exit 1; }
[[ "$prev" =~ ^[0-9]+$ ]] || { echo "HATA: v$latest etiketinin versionCode'u okunamadı." >&2; exit 1; }

if [ "$name" = "$latest" ]; then
  [ "$code" = "$prev" ] || { echo "HATA: $name zaten yayımlandı (versionCode $prev); aynı sürümde versionCode değişemez (şimdi $code)." >&2; exit 1; }
  echo "Sürüm koruması: $name yeniden derleniyor (versionCode $code)."
  exit 0
fi
newest=$(printf '%s\n%s\n' "$latest" "$name" | sort -V | tail -1)
[ "$newest" = "$name" ] || { echo "HATA: $name, yayımlanmış $latest sürümünden eski." >&2; exit 1; }
[ "$code" -gt "$prev" ] || { echo "HATA: versionName $latest -> $name arttı ama versionCode $prev -> $code artmadı. Her Android sürümünde versionCode en az 1 artmalı." >&2; exit 1; }
echo "Sürüm koruması: $latest ($prev) -> $name ($code) tamam."
