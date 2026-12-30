#!/usr/bin/env bash
# Ubuntu 22.04, x86_64. Yalnız yerel derleme ve paketleme.
set -euo pipefail
cd "$(dirname "$0")/../.."
[[ "$(uname -s)" == Linux && "$(uname -m)" == x86_64 ]]
umask 022
work=$(mktemp -d)
trap 'rm -rf -- "$work"' EXIT
app="$work/Flowy.AppDir"
dist="$PWD/dist"
mkdir -p "$dist" "$app/usr/bin" "$app/usr/share/applications" "$app/usr/share/doc/flowy"

fetch() {
    local url=$1 sha=$2 dest=$3
    curl --proto '=https' --proto-redir '=https' --fail --silent --show-error \
        --location --retry 3 --output "$dest" "$url"
    printf '%s  %s\n' "$sha" "$dest" | sha256sum --check --strict
}

fetch https://github.com/AppImage/appimagetool/releases/download/1.9.1/appimagetool-x86_64.AppImage \
    ed4ce84f0d9caff66f50bcca6ff6f35aae54ce8135408b3fa33abfc3cb384eb0 "$work/appimagetool"
fetch https://github.com/AppImage/type2-runtime/releases/download/20251108/runtime-x86_64 \
    2fca8b443c92510f1483a883f60061ad09b46b978b2631c807cd873a47ec260d "$work/runtime"
chmod 755 "$work/appimagetool"

cargo build --locked --release -p flowy-app --bin flowy-app
install -m755 "${CARGO_TARGET_DIR:-target}/release/flowy-app" "$app/usr/bin/flowy-app"
ln -s usr/bin/flowy-app "$app/AppRun"
install -m644 scripts/release/flowy.desktop "$app/flowy.desktop"
install -m644 scripts/release/flowy.desktop "$app/usr/share/applications/flowy.desktop"
for size in 16 32 64 128 256 512; do
    install -Dm644 "assets/brand/icon/flowy-$size.png" \
        "$app/usr/share/icons/hicolor/${size}x${size}/apps/flowy.png"
done
ln -s usr/share/icons/hicolor/256x256/apps/flowy.png "$app/flowy.png"
ln -s flowy.png "$app/.DirIcon"
install -m644 LICENSE THIRD_PARTY_NOTICES.md "$app/usr/share/doc/flowy/"
install -m644 crates/flowy-app/ui/icons/LICENSE "$app/usr/share/doc/flowy/icons-LICENSE"
install -m644 crates/flowy-readings/data/NOTICE.md "$app/usr/share/doc/flowy/readings-NOTICE.md"
desktop-file-validate "$app/flowy.desktop"
ldd "$app/usr/bin/flowy-app" | tee "$work/libraries"
if grep -q 'not found' "$work/libraries"; then exit 1; fi
version=$(cargo metadata --locked --format-version 1 --no-deps | python3 -c \
    'import json,sys; print(next(p["version"] for p in json.load(sys.stdin)["packages"] if p["name"] == "flowy-app"))')
name="Flowy-$version-x86_64.AppImage"
# FUSE gerektirmeden yalnız paketleyici çalışır. Flowy ikilisi başlatılmaz.
ARCH=x86_64 VERSION="$version" "$work/appimagetool" --appimage-extract-and-run \
    --runtime-file "$work/runtime" "$app" "$work/$name"
test -s "$work/$name"
install -m755 "$work/$name" "$dist/$name"
(cd "$dist" && sha256sum "$name" > "$name.sha256")
