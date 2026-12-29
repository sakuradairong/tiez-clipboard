#!/bin/sh
# Local unsigned macOS build and packaging. Does not launch the app, sign,
# notarize, run tests, or compute hashes.
set -eu

repo=$(CDPATH= cd -- "$(dirname -- "$0")/.." && pwd)
manifest="$repo/crates/tiez-gpui/Cargo.toml"
target=${TIEZ_MACOS_TARGET:-aarch64-apple-darwin}
package_dmg=0

while [ "$#" -gt 0 ]; do
    case "$1" in
        --target)
            target=$2
            shift 2
            ;;
        --universal)
            target=universal
            shift
            ;;
        --dmg)
            package_dmg=1
            shift
            ;;
        *)
            echo "Usage: $0 [--target aarch64-apple-darwin|x86_64-apple-darwin] [--universal] [--dmg]" >&2
            exit 2
            ;;
    esac
done

if [ "$(uname -s)" != Darwin ]; then
    echo "macOS is required." >&2
    exit 1
fi

version=$(sed -n 's/^version = "\([^"]*\)"/\1/p' "$manifest" | head -n 1)
if [ -z "$version" ]; then
    echo "Unable to read GPUI version." >&2
    exit 1
fi

build_one() {
    dest=$1
    cargo +1.100.1 build --locked --release --target "$dest" --manifest-path "$manifest" --bin tiez-gpui
}

if [ "$target" = universal ]; then
    build_one aarch64-apple-darwin
    build_one x86_64-apple-darwin
    binary="$repo/crates/tiez-gpui/target/universal/release/tiez-gpui"
    mkdir -p "$(dirname -- "$binary")"
    lipo -create \
        "$repo/crates/tiez-gpui/target/aarch64-apple-darwin/release/tiez-gpui" \
        "$repo/crates/tiez-gpui/target/x86_64-apple-darwin/release/tiez-gpui" \
        -output "$binary"
else
    build_one "$target"
    binary="$repo/crates/tiez-gpui/target/$target/release/tiez-gpui"
fi

if [ ! -f "$binary" ]; then
    echo "Missing release executable." >&2
    exit 1
fi

out="$repo/artifacts/macos"
app="$out/TieZ GPUI.app"
rm -rf "$app"
mkdir -p "$app/Contents/MacOS" "$app/Contents/Resources"
cp "$binary" "$app/Contents/MacOS/tiez-gpui"
chmod +x "$app/Contents/MacOS/tiez-gpui"
cp "$repo/assets/icons/icon.icns" "$app/Contents/Resources/icon.icns"
cp "$repo/LICENSE" "$app/Contents/Resources/LICENSE"
if [ -f "$repo/THIRD-PARTY-NOTICES.md" ]; then
    cp "$repo/THIRD-PARTY-NOTICES.md" "$app/Contents/Resources/THIRD-PARTY-NOTICES.md"
fi

cat > "$app/Contents/Info.plist" <<EOF
<?xml version="1.0" encoding="UTF-8"?>
<!DOCTYPE plist PUBLIC "-//Apple//DTD PLIST 1.0//EN" "http://www.apple.com/DTDs/PropertyList-1.0.dtd">
<plist version="1.0">
<dict>
  <key>CFBundleDevelopmentRegion</key>
  <string>zh-Hans</string>
  <key>CFBundleDisplayName</key>
  <string>TieZ GPUI</string>
  <key>CFBundleExecutable</key>
  <string>tiez-gpui</string>
  <key>CFBundleIconFile</key>
  <string>icon</string>
  <key>CFBundleIdentifier</key>
  <string>com.tiez.gpui</string>
  <key>CFBundleInfoDictionaryVersion</key>
  <string>6.0</string>
  <key>CFBundleName</key>
  <string>TieZ GPUI</string>
  <key>CFBundlePackageType</key>
  <string>APPL</string>
  <key>CFBundleShortVersionString</key>
  <string>$version</string>
  <key>CFBundleVersion</key>
  <string>$version</string>
  <key>LSMinimumSystemVersion</key>
  <string>12.0</string>
  <key>LSUIElement</key>
  <true/>
  <key>NSHighResolutionCapable</key>
  <true/>
</dict>
</plist>
EOF

echo "Assembled $app"
if [ "$package_dmg" -eq 1 ]; then
    dmg="$out/TieZ-GPUI-$version-macos.dmg"
    rm -f "$dmg"
    hdiutil create -volname "TieZ GPUI" -srcfolder "$app" -ov -format UDZO "$dmg"
    echo "Assembled $dmg"
fi
