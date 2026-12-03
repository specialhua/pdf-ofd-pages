#!/bin/bash
# 交叉编译并打包 arm64 deb。需要 cargo-zigbuild、zig 和 dpkg-deb。
# 输出: dist/pdf-ofd-extractor-next_<版本>_arm64.deb，可与 1.x 同时安装。
set -euo pipefail
cd "$(dirname "$0")/.."

NAME="pdf-ofd-extractor-next"
TARGET="aarch64-unknown-linux-gnu"
GLIBC="2.28"  # UOS 20
# 2.0.0-alpha.0 写成 2.0.0~alpha.0，否则 dpkg 会认为它比 2.0.0 新
VERSION=$(sed -n 's/^version = "\(.*\)"$/\1/p' crates/app/Cargo.toml | head -n 1 | sed 's/-/~/')

cargo zigbuild --release --locked --target "${TARGET}.${GLIBC}"

ROOT=$(mktemp -d)
trap 'rm -rf "$ROOT"' EXIT
install -d "$ROOT/DEBIAN" "$ROOT/usr/bin" "$ROOT/usr/share/applications" "$ROOT/usr/share/doc/$NAME"
install -m 755 "target/$TARGET/release/pdf-ofd-extractor" "$ROOT/usr/bin/$NAME"
install -m 644 "packaging/$NAME.desktop" "$ROOT/usr/share/applications/"
install -m 644 LICENSE NOTICE licenses/ofdrw-rs-NOTICE \
    licenses/LicenseRef-Slint-Royalty-free-2.0.md "$ROOT/usr/share/doc/$NAME/"
install -m 644 assets/fonts/OFL.txt "$ROOT/usr/share/doc/$NAME/OFL-fonts.txt"
for size in 16 24 48 128 256; do
    dir="$ROOT/usr/share/icons/hicolor/${size}x${size}/apps"
    install -d "$dir"
    install -m 644 "icons/pdf-ofd-extractor-${size}.png" "$dir/$NAME.png"
done

cat > "$ROOT/DEBIAN/control" <<EOF
Package: $NAME
Version: $VERSION
Section: utils
Priority: optional
Architecture: arm64
Depends: libc6 (>= $GLIBC), libfontconfig1, libx11-6, libx11-xcb1, libxcb1, libxcursor1, libxi6, libxkbcommon0, libxkbcommon-x11-0
Suggests: zenity, xdg-desktop-portal
Maintainer: specialhua <haochun1588@gmail.com>
Description: PDF与OFD页面提取工具（2.0 测试版）
 平铺 PDF 和 OFD 缩略图，支持悬停预览、选页和导出 PDF 或 OFD。
EOF
chmod 755 "$ROOT"
mkdir -p dist
# UOS 的 dpkg 需要 xz 压缩
dpkg-deb --root-owner-group -Zxz --build "$ROOT" "dist/${NAME}_${VERSION}_arm64.deb"
