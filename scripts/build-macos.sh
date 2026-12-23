#!/usr/bin/env bash
# Builds Oxytide.app (one universal binary for Apple silicon and Intel), signs it ad hoc and zips
# it into out/macos/oxytide-macos-universal.zip. Runs on a Mac with rustup and the Xcode command
# line tools. `--debug` builds a debug bundle for this Mac only, to try the demo mode in a bundle.
set -euo pipefail
cd "$(dirname "$0")/.."

profile=release
targets=(aarch64-apple-darwin x86_64-apple-darwin)
if [[ ${1:-} == --debug ]]; then
  profile=debug
  targets=("$(rustc -vV | sed -n 's/^host: //p')")
fi

version=$(sed -n 's/^version = "\(.*\)"/\1/p' Cargo.toml | head -n 1)
out=out/macos
app=$out/Oxytide.app
rm -rf "$app" "$out/oxytide-macos-universal.zip"
mkdir -p "$app/Contents/MacOS" "$app/Contents/Resources"

# Rust's own minimum for aarch64; the Info.plist says the same
export MACOSX_DEPLOYMENT_TARGET=11.0
binaries=()
for target in "${targets[@]}"; do
  if command -v rustup >/dev/null && ! rustup target list --installed | grep -qx "$target"; then
    echo "==> adding the Rust target $target"
    rustup target add "$target"
  fi
  echo "==> building $target ($profile)"
  if [[ $profile == release ]]; then
    cargo build --release --target "$target"
  else
    cargo build --target "$target"
  fi
  binaries+=("target/$target/$profile/oxytide")
done
echo "==> joining ${#binaries[@]} architecture(s)"
lipo -create -output "$app/Contents/MacOS/oxytide" "${binaries[@]}"
lipo -info "$app/Contents/MacOS/oxytide"

echo "==> icon"
iconset=$(mktemp -d)/Oxytide.iconset
mkdir -p "$iconset"
for size in 16 32 128 256 512; do
  sips -z "$size" "$size" assets/icon.png --out "$iconset/icon_${size}x${size}.png" >/dev/null
  double=$((size * 2))
  sips -z "$double" "$double" assets/icon.png --out "$iconset/icon_${size}x${size}@2x.png" >/dev/null
done
iconutil -c icns "$iconset" -o "$app/Contents/Resources/Oxytide.icns"
rm -rf "$(dirname "$iconset")"

echo "==> Info.plist (version $version)"
sed "s/@VERSION@/$version/g" assets/macos/Info.plist >"$app/Contents/Info.plist"
plutil -lint "$app/Contents/Info.plist"

# Ad hoc: Apple silicon runs only signed code. Without a Developer ID, Gatekeeper still asks
# once on the first start of a downloaded copy (see the README).
echo "==> signing ad hoc"
codesign --force --sign - --timestamp=none "$app"
codesign --verify --strict --verbose=2 "$app"

echo "==> zipping"
ditto -c -k --keepParent "$app" "$out/oxytide-macos-universal.zip"
ls -l "$out/oxytide-macos-universal.zip"
