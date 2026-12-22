#!/bin/bash
# Builds "BRIR Convolver.app" with Rust (https://rustup.rs) and the Command Line Tools.
set -euo pipefail
cd "$(dirname "$0")"

export PATH="$PATH:$HOME/.cargo/bin:/opt/homebrew/bin"
command -v cargo >/dev/null || { echo "Rust isn't installed; get it from https://rustup.rs" >&2; exit 1; }
export MACOSX_DEPLOYMENT_TARGET=14.4
TARGET=aarch64-apple-darwin
# The only place the version is written. The Cargo.toml files leave it out: cargo can't read it from a file.
VERSION="$(cat VERSION)"
[[ "$VERSION" =~ ^[0-9]+\.[0-9]+\.[0-9]+$ ]] || { echo "VERSION should be like 1.2.3, not \"$VERSION\"" >&2; exit 1; }
# Copies an Info.plist, with the version added.
info_plist() {
    cp "$1" "$2"
    plutil -replace CFBundleShortVersionString -string "$VERSION" "$2"
    plutil -replace CFBundleVersion -string "$VERSION" "$2"
}
OUT="${CARGO_TARGET_DIR:-target}/$TARGET/release"

echo "Compiling…"
cargo build --release --locked --workspace --target "$TARGET"

# Only now that it compiles is the previous build replaced.
APP="build/BRIR Convolver.app"
rm -rf "$APP"
mkdir -p "$APP/Contents/MacOS" "$APP/Contents/Resources"
cp "$OUT/BRIRConvolver" "$APP/Contents/MacOS/BRIRConvolver"

info_plist Info.plist "$APP/Contents/Info.plist"

# Virtual surround audio device (AudioServerPlugIn), shipped inside the app and installed from it.
echo "Linking surround device driver…"
DRV="$APP/Contents/Resources/BRIRConvolverSurround.driver"
mkdir -p "$DRV/Contents/MacOS"
xcrun clang -bundle -target arm64-apple-macos14.4 \
    -Wl,-exported_symbol,_BRIRConvolverDevice_Create -Wl,-dead_strip -Wl,-x \
    "$OUT/libbrirconvolver_device.a" -framework CoreFoundation \
    -o "$DRV/Contents/MacOS/BRIRConvolverSurround"
info_plist Driver/Info.plist "$DRV/Contents/Info.plist"
codesign --force --sign - --timestamp=none "$DRV" >/dev/null

# App icon: any square-ish Icon.png / Icon.jpg next to this script becomes the .icns
ICON_SRC=""
for f in Icon.png Icon.jpg Icon.jpeg Icon.heic; do [[ -f "$f" ]] && ICON_SRC="$f" && break; done
if [[ -n "$ICON_SRC" ]]; then
    ICONSET="build/AppIcon.iconset"
    rm -rf "$ICONSET"; mkdir -p "$ICONSET"
    sips -s format png "$ICON_SRC" --out build/icon_src.png >/dev/null
    for s in 16 32 128 256 512; do
        sips -z $s $s build/icon_src.png --out "$ICONSET/icon_${s}x${s}.png" >/dev/null
        sips -z $((s*2)) $((s*2)) build/icon_src.png --out "$ICONSET/icon_${s}x${s}@2x.png" >/dev/null
    done
    iconutil -c icns "$ICONSET" -o "$APP/Contents/Resources/AppIcon.icns"
    /usr/libexec/PlistBuddy -c "Add :CFBundleIconFile string AppIcon" "$APP/Contents/Info.plist"
    echo "Icon: $ICON_SRC"
fi
codesign --force --sign - --timestamp=none "$APP" >/dev/null
echo "Built: $(pwd)/$APP ($VERSION)"

if [[ "${1:-}" == "--test" ]]; then
    echo "Unit tests…"
    cargo test --quiet --locked --workspace --target "$TARGET"
    # Optional second argument: a BRIR WAV to test with. Without it a synthetic BRIR is used.
    "$APP/Contents/MacOS/BRIRConvolver" --selftest "${2:-}"
    echo "Driver test…"
    xcrun clang -O1 -Wall -target arm64-apple-macos14.4 -framework CoreAudio -framework CoreFoundation \
        Driver/DriverTest.c -o build/DriverTest
    build/DriverTest "$DRV"
fi
if [[ "${1:-}" == "--install" ]]; then
    rm -rf "/Applications/BRIR Convolver.app"
    cp -R "$APP" /Applications/
    touch "/Applications/BRIR Convolver.app"   # nudge Finder/Dock to refresh the icon
    echo "Installed to /Applications/BRIR Convolver.app"
fi
