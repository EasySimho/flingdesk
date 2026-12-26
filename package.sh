#!/bin/sh
# Builds what people download: Flingdesk.dmg for the Mac and Flingdesk.exe for Windows, in dist/.
# SIGN="Developer ID Application: ..." signs for real; without it the signature is only local.
set -e
cd "$(dirname "$0")"
export PATH="/opt/homebrew/opt/rustup/bin:$PATH" MACOSX_DEPLOYMENT_TARGET=13.0
version=$(sed -n 's/^version = "\(.*\)"/\1/p' Cargo.toml | head -1)
mkdir -p dist
if [ "$1" != --mac ]; then
    CARGO_TARGET_DIR=target/w cargo build -q --release --target x86_64-pc-windows-gnu
    cp target/w/x86_64-pc-windows-gnu/release/flingdesk.exe dist/new && mv -f dist/new dist/Flingdesk.exe
fi

# Both kinds of Mac, if their compilers are installed.
bins=
for t in aarch64-apple-darwin x86_64-apple-darwin; do
    [ -d "$(rustc --print sysroot)/lib/rustlib/$t/lib" ] || { echo "Skipping $t: rustup target add $t"; continue; }
    cargo build -q --release --target $t
    bins="$bins target/$t/release/flingdesk"
done

work=$(mktemp -d)
trap 'rm -rf "$work"' EXIT
app="$work/Flingdesk/Flingdesk.app"
mkdir -p "$app/Contents/MacOS" "$app/Contents/Resources"
lipo -create $bins -output "$app/Contents/MacOS/Flingdesk"
cp brand/flingdesk.icns "$app/Contents/Resources/"
cp LICENSE THIRD-PARTY.txt "$app/Contents/Resources/"
cat > "$app/Contents/Info.plist" <<END
<?xml version="1.0" encoding="UTF-8"?>
<!DOCTYPE plist PUBLIC "-//Apple//DTD PLIST 1.0//EN" "http://www.apple.com/DTDs/PropertyList-1.0.dtd">
<plist version="1.0"><dict>
  <key>CFBundleIdentifier</key><string>app.flingdesk.mac</string>
  <key>CFBundleName</key><string>Flingdesk</string>
  <key>CFBundleExecutable</key><string>Flingdesk</string>
  <key>CFBundleIconFile</key><string>flingdesk</string>
  <key>CFBundlePackageType</key><string>APPL</string>
  <key>CFBundleShortVersionString</key><string>$version</string>
  <key>CFBundleVersion</key><string>$version</string>
  <key>LSMinimumSystemVersion</key><string>13.0</string>
  <key>LSUIElement</key><true/>
  <key>NSHighResolutionCapable</key><true/>
  <key>NSHumanReadableCopyright</key><string>GPL-3.0-or-later</string>
  <key>NSAppleEventsUsageDescription</key><string>To know which page or folder a window is showing, so it can reopen on your PC.</string>
  <key>NSLocalNetworkUsageDescription</key><string>To find your PC and talk to it. Nothing leaves your network.</string>
</dict></plist>
END
if [ -n "$SIGN" ]; then
    codesign --force --options runtime --timestamp --entitlements assets/entitlements.plist --sign "$SIGN" "$app"
else
    codesign --force --sign - "$app"
fi
codesign --verify --strict "$app"
rm -rf dist/Flingdesk.app
cp -R "$app" dist/
ln -s /Applications "$work/Flingdesk/Applications"
hdiutil create -quiet -ov -fs HFS+ -format UDZO -volname Flingdesk -srcfolder "$work/Flingdesk" dist/Flingdesk.dmg
(cd dist && shasum -a 256 Flingdesk.dmg $([ -f Flingdesk.exe ] && echo Flingdesk.exe) > SHA256SUMS && cat SHA256SUMS)
