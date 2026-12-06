#!/bin/bash
# 构建 macOS .app 应用包和 .dmg 安装镜像。
# 仅使用 macOS 自带工具（sips、iconutil、codesign、hdiutil）。
# 输出:
#   dist/PDF与OFD页面整理.app
#   dist/pdf-ofd-pages_<版本>_macos_<架构>.dmg
set -euo pipefail
cd "$(dirname "$0")/.."

if [[ "$(uname -s)" != "Darwin" ]]; then
    echo "此脚本需要在 macOS 环境下运行" >&2
    exit 1
fi

BIN_NAME="pdf-ofd-pages"
APP_NAME="PDF与OFD页面整理"
DISPLAY_NAME="PDF 与 OFD 页面整理"
BUNDLE_ID="io.github.specialhua.pdf-ofd-pages"
VERSION=$(sed -n 's/^version = "\(.*\)"$/\1/p' crates/app/Cargo.toml | head -n 1)

ARCH="${MACOS_ARCH:-$(uname -m)}"
case "$ARCH" in
    arm64|aarch64)
        RUST_TARGET="aarch64-apple-darwin"
        DMG_ARCH="arm64"
        MIN_MACOS="11.0"
        ;;
    x86_64)
        RUST_TARGET="x86_64-apple-darwin"
        DMG_ARCH="x86_64"
        MIN_MACOS="10.15"
        ;;
    *)
        echo "不支持的 macOS 架构：$ARCH" >&2
        exit 1
        ;;
esac

cargo build --release --locked --target "$RUST_TARGET"

mkdir -p dist
APP_BUNDLE="dist/${APP_NAME}.app"
DMG_PATH="dist/${BIN_NAME}_${VERSION}_macos_${DMG_ARCH}.dmg"
rm -rf "$APP_BUNDLE" "$DMG_PATH"

WORK=$(mktemp -d)
trap 'rm -rf "$WORK"' EXIT

# 生成 .icns 应用图标
ICONSET="$WORK/AppIcon.iconset"
mkdir -p "$ICONSET"
cp "icons/pdf-ofd-pages-16.png" "$ICONSET/icon_16x16.png"
sips -z 32 32 "icons/pdf-ofd-pages-256.png" --out "$ICONSET/icon_16x16@2x.png" >/dev/null
cp "$ICONSET/icon_16x16@2x.png" "$ICONSET/icon_32x32.png"
sips -z 64 64 "icons/pdf-ofd-pages-256.png" --out "$ICONSET/icon_32x32@2x.png" >/dev/null
cp "icons/pdf-ofd-pages-128.png" "$ICONSET/icon_128x128.png"
cp "icons/pdf-ofd-pages-256.png" "$ICONSET/icon_128x128@2x.png"
cp "icons/pdf-ofd-pages-256.png" "$ICONSET/icon_256x256.png"
sips -z 512 512 "icons/pdf-ofd-pages-256.png" --out "$ICONSET/icon_256x256@2x.png" >/dev/null
cp "$ICONSET/icon_256x256@2x.png" "$ICONSET/icon_512x512.png"
sips -z 1024 1024 "icons/pdf-ofd-pages-256.png" --out "$ICONSET/icon_512x512@2x.png" >/dev/null

# 组装 .app 目录结构
mkdir -p \
    "$APP_BUNDLE/Contents/MacOS" \
    "$APP_BUNDLE/Contents/Resources/licenses"

install -m 755 "target/$RUST_TARGET/release/$BIN_NAME" "$APP_BUNDLE/Contents/MacOS/$BIN_NAME"
ICNS_OUT="$APP_BUNDLE/Contents/Resources/AppIcon.icns"
if ! iconutil -c icns "$ICONSET" -o "$ICNS_OUT" 2>/dev/null; then
    python3 - "$ICONSET" "$ICNS_OUT" <<'PY'
import os, struct, sys

iconset, out_path = sys.argv[1], sys.argv[2]
entries = [
    (b"icp4", "icon_16x16.png"),
    (b"ic11", "icon_16x16@2x.png"),
    (b"icp5", "icon_32x32.png"),
    (b"ic12", "icon_32x32@2x.png"),
    (b"ic07", "icon_128x128.png"),
    (b"ic13", "icon_128x128@2x.png"),
    (b"ic08", "icon_256x256.png"),
    (b"ic14", "icon_256x256@2x.png"),
    (b"ic09", "icon_512x512.png"),
    (b"ic10", "icon_512x512@2x.png"),
]
chunks = []
for code, name in entries:
    with open(os.path.join(iconset, name), "rb") as fh:
        data = fh.read()
    chunks.append(code + struct.pack(">I", 8 + len(data)) + data)
body = b"".join(chunks)
with open(out_path, "wb") as fh:
    fh.write(b"icns" + struct.pack(">I", 8 + len(body)) + body)
PY
fi

install -m 644 \
    LICENSE \
    NOTICE \
    licenses/ofdrw-rs-NOTICE \
    licenses/LicenseRef-Slint-Royalty-free-2.0.md \
    "$APP_BUNDLE/Contents/Resources/licenses/"
install -m 644 assets/fonts/OFL.txt "$APP_BUNDLE/Contents/Resources/licenses/OFL-fonts.txt"

cat > "$APP_BUNDLE/Contents/Info.plist" <<EOF
<?xml version="1.0" encoding="UTF-8"?>
<!DOCTYPE plist PUBLIC "-//Apple//DTD PLIST 1.0//EN" "http://www.apple.com/DTDs/PropertyList-1.0.dtd">
<plist version="1.0">
<dict>
    <key>CFBundleDevelopmentRegion</key>
    <string>zh_CN</string>
    <key>CFBundleDisplayName</key>
    <string>${DISPLAY_NAME}</string>
    <key>CFBundleExecutable</key>
    <string>${BIN_NAME}</string>
    <key>CFBundleIconFile</key>
    <string>AppIcon</string>
    <key>CFBundleIdentifier</key>
    <string>${BUNDLE_ID}</string>
    <key>CFBundleInfoDictionaryVersion</key>
    <string>6.0</string>
    <key>CFBundleName</key>
    <string>${APP_NAME}</string>
    <key>CFBundlePackageType</key>
    <string>APPL</string>
    <key>CFBundleShortVersionString</key>
    <string>${VERSION}</string>
    <key>CFBundleVersion</key>
    <string>${VERSION}</string>
    <key>LSApplicationCategoryType</key>
    <string>public.app-category.utilities</string>
    <key>LSMinimumSystemVersion</key>
    <string>${MIN_MACOS}</string>
    <key>NSHighResolutionCapable</key>
    <true/>
    <key>NSPrincipalClass</key>
    <string>NSApplication</string>
    <key>CFBundleDocumentTypes</key>
    <array>
        <dict>
            <key>CFBundleTypeName</key>
            <string>PDF Document</string>
            <key>CFBundleTypeRole</key>
            <string>Viewer</string>
            <key>LSHandlerRank</key>
            <string>Alternate</string>
            <key>LSItemContentTypes</key>
            <array>
                <string>com.adobe.pdf</string>
            </array>
        </dict>
        <dict>
            <key>CFBundleTypeName</key>
            <string>OFD Document</string>
            <key>CFBundleTypeRole</key>
            <string>Viewer</string>
            <key>LSHandlerRank</key>
            <string>Alternate</string>
            <key>LSItemContentTypes</key>
            <array>
                <string>org.ofdspec.ofd</string>
            </array>
        </dict>
        <dict>
            <key>CFBundleTypeName</key>
            <string>OFD File</string>
            <key>CFBundleTypeRole</key>
            <string>Viewer</string>
            <key>LSHandlerRank</key>
            <string>Alternate</string>
            <key>CFBundleTypeExtensions</key>
            <array>
                <string>ofd</string>
                <string>OFD</string>
            </array>
        </dict>
    </array>
    <key>UTImportedTypeDeclarations</key>
    <array>
        <dict>
            <key>UTTypeIdentifier</key>
            <string>org.ofdspec.ofd</string>
            <key>UTTypeDescription</key>
            <string>OFD Document</string>
            <key>UTTypeConformsTo</key>
            <array>
                <string>public.data</string>
                <string>public.composite-content</string>
                <string>public.zip-archive</string>
            </array>
            <key>UTTypeTagSpecification</key>
            <dict>
                <key>public.filename-extension</key>
                <array>
                    <string>ofd</string>
                    <string>OFD</string>
                </array>
                <key>public.mime-type</key>
                <array>
                    <string>application/ofd</string>
                </array>
            </dict>
        </dict>
    </array>
</dict>
</plist>
EOF

# 默认进行 ad-hoc 签名，便于 Apple Silicon 本机运行；正式分发可通过 CODESIGN_IDENTITY 指定开发者证书
codesign --force --deep --sign "${CODESIGN_IDENTITY:--}" "$APP_BUNDLE"

# 打包带 /Applications 快捷方式的 .dmg 镜像
DMG_STAGE="$WORK/dmg"
mkdir -p "$DMG_STAGE"
cp -R "$APP_BUNDLE" "$DMG_STAGE/"
ln -s /Applications "$DMG_STAGE/Applications"

hdiutil create \
    -volname "$APP_NAME" \
    -srcfolder "$DMG_STAGE" \
    -ov \
    -format UDZO \
    "$DMG_PATH"

echo "已生成应用包：$APP_BUNDLE"
echo "已生成安装镜像：$DMG_PATH"
