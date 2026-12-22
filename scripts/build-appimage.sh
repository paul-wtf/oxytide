#!/usr/bin/env bash
# Packs a built Linux program into out/linux/oxytide-x86_64.AppImage:
#   scripts/build-appimage.sh target/release/oxytide
# Fetches appimagetool and the AppImage runtime (pinned, checked against their SHA-256) on the
# first run. Needs no FUSE: the tool unpacks itself.
set -euo pipefail
cd "$(dirname "$0")/.."

binary=${1:?usage: build-appimage.sh <path to the oxytide program>}
tools=target/appimage-tools
tool_url=https://github.com/AppImage/appimagetool/releases/download/1.9.1/appimagetool-x86_64.AppImage
tool_sha=ed4ce84f0d9caff66f50bcca6ff6f35aae54ce8135408b3fa33abfc3cb384eb0
runtime_url=https://github.com/AppImage/type2-runtime/releases/download/20251108/runtime-x86_64
runtime_sha=2fca8b443c92510f1483a883f60061ad09b46b978b2631c807cd873a47ec260d

fetch() {
  local url=$1 sha=$2 file=$3
  if [[ ! -f $file ]] || ! echo "$sha  $file" | sha256sum --check --status; then
    echo "==> downloading $url"
    curl -fL --retry 3 -o "$file" "$url"
    echo "$sha  $file" | sha256sum --check
  fi
}
mkdir -p "$tools"
fetch "$tool_url" "$tool_sha" "$tools/appimagetool"
fetch "$runtime_url" "$runtime_sha" "$tools/runtime-x86_64"
chmod +x "$tools/appimagetool"

echo "==> AppDir"
appdir=$(mktemp -d)/Oxytide.AppDir
mkdir -p "$appdir/usr/bin"
install -m 755 "$binary" "$appdir/usr/bin/oxytide"
cp assets/icon.png "$appdir/oxytide.png"
ln -s oxytide.png "$appdir/.DirIcon"
cat >"$appdir/AppRun" <<'APPRUN'
#!/bin/sh
HERE="$(dirname "$(readlink -f "$0")")"
exec "$HERE/usr/bin/oxytide" "$@"
APPRUN
chmod 755 "$appdir/AppRun"
cat >"$appdir/oxytide.desktop" <<'DESKTOP'
[Desktop Entry]
Type=Application
Name=Oxytide
Comment=A simple, native TIDAL client
Exec=oxytide %u
Icon=oxytide
Terminal=false
Categories=AudioVideo;Audio;Player;
MimeType=x-scheme-handler/spotify;x-scheme-handler/tidal;
StartupWMClass=oxytide
DESKTOP

echo "==> packing"
mkdir -p out/linux
rm -f out/linux/oxytide-x86_64.AppImage
APPIMAGE_EXTRACT_AND_RUN=1 ARCH=x86_64 "$tools/appimagetool" --no-appstream \
  --runtime-file "$tools/runtime-x86_64" "$appdir" out/linux/oxytide-x86_64.AppImage
rm -rf "$(dirname "$appdir")"
ls -l out/linux/oxytide-x86_64.AppImage
