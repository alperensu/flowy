#!/usr/bin/env bash
# Sürüm koruması yerel Git etiketlerini okur; ağ varsa önce etiketleri çeker, yoksa yereliyle sürer.
# Ortak X.Y.Z sürümü ile eski X.Y.Z-android.1 aynı Android sürümüdür.
# Yeni sürümde versionCode artmalı, yeniden derlemede aynı kalmalıdır.
set -euo pipefail
cd "$(dirname "$0")/.."
gradle=android/app/build.gradle.kts
field() { tr -d '\r' | grep -E "^\s*$1 *=" | head -1 | sed -E 's/^[^=]*= *"?([^"]*)"?.*/\1/'; }

# SemVer bileşenlerini sayısal sırala. Düz sürümde N=1.
number='(0|[1-9][0-9]*)'
pattern="^$number\.$number\.$number(-android\.([1-9][0-9]*))?$"
key() {
  [[ $1 =~ $pattern ]] || return 1
  printf '%s %s %s %s' "${BASH_REMATCH[1]}" "${BASH_REMATCH[2]}" \
    "${BASH_REMATCH[3]}" "${BASH_REMATCH[5]:-1}"
}
sort_keys() { LC_ALL=C sort -k1,1n -k2,2n -k3,3n -k4,4n; }

name=$(field versionName < "$gradle")
code=$(field versionCode < "$gradle")
current=$(key "$name") \
  || { echo "HATA: versionName '$name' biçimi X.Y.Z veya X.Y.Z-android.N olmalı." >&2; exit 1; }
[[ "$code" =~ ^[0-9]+$ ]] || { echo "HATA: versionCode '$code' okunamadı." >&2; exit 1; }

git fetch --tags --quiet 2>/dev/null || true
# Eşit sürümlerde önce ortak etiketi işle. Eski Windows etiketlerinde
# Gradle dosyası olmayabilir veya önceki Android sürümü kalmış olabilir.
tags=$(git tag -l 'v*')
ordered=$(while IFS= read -r tag; do
  tag_key=$(key "${tag#v}") || continue
  printf '%s %s\n' "$tag_key" "$tag"
done <<< "$tags" | sort_keys)

latest=
previous=
prev=0
while read -r major minor patch build tag; do
  [[ -n "$tag" ]] || continue
  published="$major $minor $patch $build"
  if [[ $tag != *-android.* ]]; then
    git cat-file -e "$tag:$gradle" 2>/dev/null || continue
    config=$(git show "$tag:$gradle")
    recorded=$(field versionName <<< "$config") || continue
    [[ "$recorded" == "${tag#v}" ]] || continue
  else
    config=$(git show "$tag:$gradle" 2>/dev/null) \
      || { echo "HATA: $tag etiketinde $gradle okunamadı." >&2; exit 1; }
  fi
  value=$(field versionCode <<< "$config") \
    || { echo "HATA: $tag etiketinin versionCode'u okunamadı." >&2; exit 1; }
  [[ "$value" =~ ^[0-9]+$ ]] || { echo "HATA: $tag etiketinin versionCode'u okunamadı." >&2; exit 1; }
  if [[ "$published" == "$previous" ]]; then
    [[ "$value" == "$prev" ]] \
      || { echo "HATA: $tag ve v$latest aynı sürümde farklı versionCode taşıyor." >&2; exit 1; }
    continue
  fi
  if [[ $tag != *-android.* && "$value" -le "$prev" ]]; then
    continue
  fi
  latest=${tag#v}
  previous=$published
  prev=$value
done <<< "$ordered"

if [ -z "$latest" ]; then
  echo "Sürüm koruması: önceki Android etiketi yok; $name ($code) kabul edildi."
  exit 0
fi
if [ "$current" = "$previous" ]; then
  [ "$code" = "$prev" ] || { echo "HATA: $name zaten yayımlandı (versionCode $prev); aynı sürümde versionCode değişemez (şimdi $code)." >&2; exit 1; }
  echo "Sürüm koruması: $name yeniden derleniyor (versionCode $code)."
  exit 0
fi
newest=$(printf '%s\n%s\n' "$previous" "$current" | sort_keys | tail -1)
[ "$newest" = "$current" ] || { echo "HATA: $name, yayımlanmış $latest sürümünden eski." >&2; exit 1; }
[ "$code" -gt "$prev" ] || { echo "HATA: versionName $latest -> $name arttı ama versionCode $prev -> $code artmadı. Her Android sürümünde versionCode en az 1 artmalı." >&2; exit 1; }
echo "Sürüm koruması: $latest ($prev) -> $name ($code) tamam."
