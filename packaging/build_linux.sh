#!/bin/bash
# 构建通用现代 Linux 发行包（desktop 档：FemtoVG GPU 加速优先并保留软件渲染回退，多核并发缩略图）。
# 适用 Ubuntu / Debian / Fedora / Arch / Deepin 等主流桌面发行版。
#
# 用法:
#   bash packaging/build_linux.sh                         # 本机架构原生构建
#   LINUX_ARCH=amd64 USE_ZIGBUILD=1 bash packaging/build_linux.sh
#   LINUX_ARCH=arm64 USE_ZIGBUILD=1 bash packaging/build_linux.sh
#
# 环境变量:
#   LINUX_ARCH    目标架构（amd64 / x86_64 / arm64 / aarch64，默认当前机器架构）
#   USE_ZIGBUILD  设为 1 时通过 cargo-zigbuild 指定 GLIBC 基线（便于跨发行版兼容）
#   GLIBC         配合 USE_ZIGBUILD 使用的 glibc 版本，默认 2.31（Ubuntu 20.04 / Debian 11 基线）
#   APPIMAGETOOL  可选 appimagetool 路径；若系统中存在 appimagetool 则自动产出 .AppImage
#
# 输出（按本机可用工具自动生成）:
#   dist/pdf-ofd-pages_<版本>_linux_<架构>.tar.gz
#   dist/pdf-ofd-pages_<版本>_linux_<架构>.deb       （需要 dpkg-deb）
#   dist/pdf-ofd-pages_<版本>_linux_<架构>.AppImage  （需要 appimagetool）
set -euo pipefail
cd "$(dirname "$0")/.."

NAME="pdf-ofd-pages"
RAW_VERSION=$(sed -n 's/^version = "\(.*\)"$/\1/p' crates/app/Cargo.toml | head -n 1)
DEB_VERSION=$(echo "$RAW_VERSION" | sed 's/-/~/')
ARCH_INPUT="${LINUX_ARCH:-$(uname -m)}"

case "$ARCH_INPUT" in
    x86_64|amd64)
        RUST_TARGET="x86_64-unknown-linux-gnu"
        DEB_ARCH="amd64"
        PKG_ARCH="x86_64"
        APPIMAGE_ARCH="x86_64"
        ;;
    aarch64|arm64)
        RUST_TARGET="aarch64-unknown-linux-gnu"
        DEB_ARCH="arm64"
        PKG_ARCH="arm64"
        APPIMAGE_ARCH="aarch64"
        ;;
    *)
        echo "不支持的 Linux 架构：$ARCH_INPUT（可选 amd64 / arm64）" >&2
        exit 1
        ;;
esac

GLIBC="${GLIBC:-2.31}"
if [[ "${USE_ZIGBUILD:-0}" == "1" ]]; then
    cargo zigbuild --release --locked --target "${RUST_TARGET}.${GLIBC}"
    BIN_PATH="target/${RUST_TARGET}/release/${NAME}"
else
    cargo build --release --locked --target "$RUST_TARGET"
    BIN_PATH="target/${RUST_TARGET}/release/${NAME}"
fi

if [[ ! -f "$BIN_PATH" ]]; then
    echo "未找到编译产物：$BIN_PATH" >&2
    exit 1
fi

mkdir -p dist
WORK=$(mktemp -d)
trap 'rm -rf "$WORK"' EXIT

# 1. 通用便携 .tar.gz
TAR_ROOT="$WORK/${NAME}_${RAW_VERSION}_linux_${PKG_ARCH}"
install -d "$TAR_ROOT/licenses" "$TAR_ROOT/icons"
install -m 755 "$BIN_PATH" "$TAR_ROOT/$NAME"
install -m 644 "packaging/$NAME.desktop" "$TAR_ROOT/"
install -m 644 LICENSE NOTICE licenses/ofdrw-rs-NOTICE \
    licenses/LicenseRef-Slint-Royalty-free-2.0.md "$TAR_ROOT/licenses/"
install -m 644 assets/fonts/OFL.txt "$TAR_ROOT/licenses/OFL-fonts.txt"
install -m 644 icons/pdf-ofd-pages-*.png "$TAR_ROOT/icons/"

TAR_OUT="dist/${NAME}_${RAW_VERSION}_linux_${PKG_ARCH}.tar.gz"
tar -C "$WORK" -czf "$TAR_OUT" "${NAME}_${RAW_VERSION}_linux_${PKG_ARCH}"
echo "已生成通用 Linux 压缩包：$TAR_OUT"

# 2. 通用 .deb（若系统存在 dpkg-deb）
if command -v dpkg-deb >/dev/null 2>&1; then
    DEB_ROOT="$WORK/deb"
    install -d "$DEB_ROOT/DEBIAN" "$DEB_ROOT/usr/bin" \
        "$DEB_ROOT/usr/share/applications" "$DEB_ROOT/usr/share/doc/$NAME"
    install -m 755 "$BIN_PATH" "$DEB_ROOT/usr/bin/$NAME"
    install -m 644 "packaging/$NAME.desktop" "$DEB_ROOT/usr/share/applications/"
    install -m 644 LICENSE NOTICE licenses/ofdrw-rs-NOTICE \
        licenses/LicenseRef-Slint-Royalty-free-2.0.md "$DEB_ROOT/usr/share/doc/$NAME/"
    install -m 644 assets/fonts/OFL.txt "$DEB_ROOT/usr/share/doc/$NAME/OFL-fonts.txt"
    for size in 16 24 32 48 64 128 256 512 1024; do
        dir="$DEB_ROOT/usr/share/icons/hicolor/${size}x${size}/apps"
        install -d "$dir"
        install -m 644 "icons/pdf-ofd-pages-${size}.png" "$dir/$NAME.png"
    done

    cat > "$DEB_ROOT/DEBIAN/control" <<EOF
Package: $NAME
Version: $DEB_VERSION
Section: utils
Priority: optional
Architecture: $DEB_ARCH
Depends: libc6 (>= $GLIBC), libfontconfig1, libxkbcommon0
Recommends: libgl1, libegl1, libx11-6, libx11-xcb1, libxcb1, libxcursor1, libxi6, libxkbcommon-x11-0, xdg-desktop-portal
Suggests: zenity
Maintainer: specialhua <haochun1588@gmail.com>
Description: PDF与OFD页面整理工具（通用桌面加速版）
 平铺 PDF 和 OFD 缩略图，支持悬停预览、选页整理并导出 PDF 或 OFD。
 默认优先使用 FemtoVG GPU 加速并在异常时回退到软件渲染，适合现代 Linux 桌面。
EOF
    chmod 755 "$DEB_ROOT"
    DEB_OUT="dist/${NAME}_${DEB_VERSION}_linux_${DEB_ARCH}.deb"
    dpkg-deb --root-owner-group -Zxz --build "$DEB_ROOT" "$DEB_OUT"
    echo "已生成通用 Linux deb：$DEB_OUT"
else
    echo "未检测到 dpkg-deb，已跳过通用 .deb 构建。"
fi

# 3. 通用 .AppImage（若系统存在 appimagetool）
TOOL="${APPIMAGETOOL:-$(command -v appimagetool || true)}"
if [[ -n "$TOOL" ]]; then
    APPDIR="$WORK/AppDir"
    install -d "$APPDIR/usr/bin" "$APPDIR/usr/share/applications" "$APPDIR/usr/share/doc/$NAME"
    install -m 755 "$BIN_PATH" "$APPDIR/usr/bin/$NAME"
    sed 's|^Exec=/usr/bin/|Exec=|' "packaging/$NAME.desktop" > "$APPDIR/$NAME.desktop"
    cp "$APPDIR/$NAME.desktop" "$APPDIR/usr/share/applications/$NAME.desktop"
    install -m 644 "icons/pdf-ofd-pages-256.png" "$APPDIR/$NAME.png"
    ln -sf "$NAME.png" "$APPDIR/.DirIcon"
    install -m 644 LICENSE NOTICE licenses/ofdrw-rs-NOTICE \
        licenses/LicenseRef-Slint-Royalty-free-2.0.md "$APPDIR/usr/share/doc/$NAME/"
    install -m 644 assets/fonts/OFL.txt "$APPDIR/usr/share/doc/$NAME/OFL-fonts.txt"
    for size in 16 24 32 48 64 128 256 512 1024; do
        dir="$APPDIR/usr/share/icons/hicolor/${size}x${size}/apps"
        install -d "$dir"
        install -m 644 "icons/pdf-ofd-pages-${size}.png" "$dir/$NAME.png"
    done

    cat > "$APPDIR/AppRun" <<'EOF'
#!/bin/sh
HERE="$(dirname "$(readlink -f "$0")")"
exec "$HERE/usr/bin/pdf-ofd-pages" "$@"
EOF
    chmod 755 "$APPDIR/AppRun"

    APPIMAGE_OUT="dist/${NAME}_${RAW_VERSION}_linux_${PKG_ARCH}.AppImage"
    ARCH="$APPIMAGE_ARCH" "$TOOL" --appimage-extract-and-run "$APPDIR" "$APPIMAGE_OUT" 2>/dev/null \
        || ARCH="$APPIMAGE_ARCH" "$TOOL" "$APPDIR" "$APPIMAGE_OUT"
    echo "已生成通用 Linux AppImage：$APPIMAGE_OUT"
else
    echo "未检测到 appimagetool，已跳过 .AppImage 构建。"
fi
