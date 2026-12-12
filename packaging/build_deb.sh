#!/bin/bash
# 交叉编译并打包 UOS 20 离线兼容 deb（compat 档：纯软件渲染、无显卡驱动依赖、glibc 2.28、xz 压缩）。
# 需要 cargo-zigbuild、zig 和 dpkg-deb。
# 用法:
#   bash packaging/build_deb.sh                 # 默认 arm64
#   UOS_ARCH=amd64 bash packaging/build_deb.sh  # 可选 amd64
# 输出: dist/pdf-ofd-pages_<版本>_uos20_<架构>.deb
set -euo pipefail
cd "$(dirname "$0")/.."

NAME="pdf-ofd-pages"
ARCH="${UOS_ARCH:-arm64}"
case "$ARCH" in
    arm64|aarch64)
        TARGET="aarch64-unknown-linux-gnu"
        DEB_ARCH="arm64"
        ;;
    amd64|x86_64)
        TARGET="x86_64-unknown-linux-gnu"
        DEB_ARCH="amd64"
        ;;
    *)
        echo "不支持的 UOS 架构：$ARCH（可选 arm64 / amd64）" >&2
        exit 1
        ;;
esac

GLIBC="2.28"  # UOS 20
# 2.0.0-alpha.0 写成 2.0.0~alpha.0，否则 dpkg 会认为它比 2.0.0 新
VERSION=$(sed -n 's/^version = "\(.*\)"$/\1/p' crates/app/Cargo.toml | head -n 1 | sed 's/-/~/')

cargo zigbuild --release --locked --no-default-features --features compat --target "${TARGET}.${GLIBC}"

ROOT=$(mktemp -d)
trap 'rm -rf "$ROOT"' EXIT
install -d "$ROOT/DEBIAN" "$ROOT/usr/bin" "$ROOT/usr/share/applications" "$ROOT/usr/share/doc/$NAME"
install -m 755 "target/$TARGET/release/$NAME" "$ROOT/usr/bin/$NAME"
install -m 644 "packaging/$NAME.desktop" "$ROOT/usr/share/applications/"
install -m 644 LICENSE NOTICE licenses/ofdrw-rs-NOTICE \
    licenses/LicenseRef-Slint-Royalty-free-2.0.md "$ROOT/usr/share/doc/$NAME/"
install -m 644 assets/fonts/OFL.txt "$ROOT/usr/share/doc/$NAME/OFL-fonts.txt"
for size in 16 24 32 48 64 128 256 512 1024; do
    dir="$ROOT/usr/share/icons/hicolor/${size}x${size}/apps"
    install -d "$dir"
    install -m 644 "icons/pdf-ofd-pages-${size}.png" "$dir/$NAME.png"
done

cat > "$ROOT/DEBIAN/control" <<EOF
Package: $NAME
Version: $VERSION
Section: utils
Priority: optional
Architecture: $DEB_ARCH
Depends: libc6 (>= $GLIBC), libfontconfig1, libx11-6, libx11-xcb1, libxcb1, libxcursor1, libxi6, libxkbcommon0, libxkbcommon-x11-0
Suggests: zenity, xdg-desktop-portal
Maintainer: specialhua <haochun1588@gmail.com>
Description: PDF与OFD页面整理工具（UOS 离线兼容版）
 平铺 PDF 和 OFD 缩略图，支持悬停预览、选页整理并导出 PDF 或 OFD。
 使用纯软件渲染与保守并发策略，面向离线 UOS 20 等受限环境优化兼容性。
EOF
chmod 755 "$ROOT"
mkdir -p dist
OUT="dist/${NAME}_${VERSION}_uos20_${DEB_ARCH}.deb"
# UOS 的 dpkg 需要 xz 压缩
dpkg-deb --root-owner-group -Zxz --build "$ROOT" "$OUT"
echo "已生成 UOS 兼容安装包：$OUT"
