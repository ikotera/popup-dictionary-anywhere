#!/bin/bash
# Builds "Popup Dictionary Anywhere.app" into dist/.
# Copy that bundle into /Applications to install it.
set -euo pipefail

cd "$(dirname "$0")/.."
APP_NAME="Popup Dictionary Anywhere"
BUNDLE_ID="com.ikotera.popup-dictionary-anywhere"
VERSION="0.1"
DIST="dist"
APP="$DIST/$APP_NAME.app"

echo "==> building the binary"
cargo build --release

echo "==> drawing the icons"
ICONSET="$DIST/AppIcon.iconset"
rm -rf "$APP" "$ICONSET"
mkdir -p "$ICONSET" "$APP/Contents/MacOS" "$APP/Contents/Resources/ja.lproj"
for size in 16 32 128 256 512; do
    swift packaging/icon.swift "$size" "$ICONSET/icon_${size}x${size}.png" >/dev/null
    swift packaging/icon.swift "$((size * 2))" "$ICONSET/icon_${size}x${size}@2x.png" >/dev/null
done
iconutil -c icns "$ICONSET" -o "$APP/Contents/Resources/AppIcon.icns"
rm -rf "$ICONSET"
# The menu-bar glyph is compiled into the binary; refresh it so both come
# from the same drawing code.
swift packaging/icon.swift 36 assets/menubar@2x.png >/dev/null
swift packaging/icon.swift 36 assets/menubar@2x.png --template >/dev/null

echo "==> assembling the bundle"
cp target/release/mouse-dict-ocr "$APP/Contents/MacOS/$APP_NAME"

# The DCSCopyDefinitionMarkup helper (see dcs.rs::lookup_markup and this
# file's own comment); -O0 is required, not incidental - see
# dcs_markup_helper.c's file comment for why.
clang -O0 -framework CoreFoundation packaging/dcs_markup_helper.c \
    -o "$APP/Contents/MacOS/dcs-markup-helper"

cat > "$APP/Contents/Info.plist" <<PLIST
<?xml version="1.0" encoding="UTF-8"?>
<!DOCTYPE plist PUBLIC "-//Apple//DTD PLIST 1.0//EN" "http://www.apple.com/DTDs/PropertyList-1.0.dtd">
<plist version="1.0">
<dict>
    <key>CFBundleName</key><string>$APP_NAME</string>
    <key>CFBundleDisplayName</key><string>$APP_NAME</string>
    <key>CFBundleExecutable</key><string>$APP_NAME</string>
    <key>CFBundleIdentifier</key><string>$BUNDLE_ID</string>
    <key>CFBundlePackageType</key><string>APPL</string>
    <key>CFBundleShortVersionString</key><string>$VERSION</string>
    <key>CFBundleVersion</key><string>$VERSION</string>
    <key>CFBundleIconFile</key><string>AppIcon</string>
    <key>CFBundleDevelopmentRegion</key><string>ja</string>
    <!-- 26.0 (not the previous 13.0): the popup and settings panel's
         Liquid Glass backdrop uses NSGlassEffectView, introduced in
         macOS 26. -->
    <key>LSMinimumSystemVersion</key><string>26.0</string>
    <key>NSHighResolutionCapable</key><true/>
    <!-- Menu-bar only: no Dock icon, no menu bar of its own. -->
    <key>LSUIElement</key><true/>
</dict>
</plist>
PLIST

# Japanese name, shown in Finder and the login-items list on a Japanese system.
printf '"CFBundleName" = "どこでもポップアップ辞書";\n"CFBundleDisplayName" = "どこでもポップアップ辞書";\n' \
    > "$APP/Contents/Resources/ja.lproj/InfoPlist.strings"

# An ad-hoc signature keeps the bundle identity stable, which is what the
# Accessibility and Screen Recording permissions are remembered against.
codesign --force --deep --sign - "$APP" >/dev/null 2>&1 \
    && echo "==> signed (ad-hoc)" \
    || echo "==> codesign failed; permissions may need re-granting after each rebuild"

echo "==> done: $APP"
echo "    install with: cp -R \"$APP\" /Applications/"
