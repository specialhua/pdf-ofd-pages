# pdf-ofd-pages（PDF 与 OFD 页面整理）

基于 Rust 与 Slint 的轻量跨平台页面整理小工具，支持 **macOS、Windows、通用现代 Linux** 以及 **统信 UOS V20（离线兼容）**。专注丝滑打开 PDF / OFD、快速平铺与悬停大图预览，支持**选页、无损页面旋转、拖拽调整页序、移除与撤销重做**，并可导出为 PDF 或原生 OFD（原生 OFD 导出保留所选页面所在文档体的附件、有效跳转，并支持自定义页序与刚体旋转）。

[![Made with Slint](https://raw.githubusercontent.com/slint-ui/slint/master/logo/MadeWithSlint-logo-whitebg.png)](https://slint.dev/)

## 构建档位（Feature 分层）

项目通过一套核心代码维护两套构建档位：

| 档位 | Cargo 参数 | 适用平台 | 特点 |
| :--- | :--- | :--- | :--- |
| **`desktop`（默认）** | 默认开启 | macOS / Windows / 主流 Linux | FemtoVG GPU 硬件加速优先（保留软件渲染兜底）、多核并发缩略图（PDF/OFD 统一线程池）、更大缓存与相邻行预取 |
| **`compat`** | `--no-default-features --features compat` | 统信 UOS 20 / 离线受限 Linux | 纯软件渲染（零显卡驱动依赖）、保守并发与缓存上限、锁定 `glibc 2.28` 与 `xz` 压缩 `.deb` |

在 `desktop` 档运行遇到异常显卡或远程桌面环境时，可通过环境变量 `PDF_OFD_PAGES_RENDERER=software` 强制切换为软件渲染，并在应用内「诊断」页查看当前档位、窗口后端与渲染模式。

## 开发构建与测试

```sh
# 通用桌面版（desktop，默认）
cargo run --locked
cargo test --locked
cargo clippy --locked --all-targets -- -D warnings

# UOS 兼容版（compat）
cargo test --locked --no-default-features --features compat
cargo clippy --locked --all-targets --no-default-features --features compat -- -D warnings
```

首次构建需要获取 Cargo 依赖。OFD 引擎的来源、固定版本和跟随 Java 版 OFDRW 的联动流程见 [OFD 引擎与对标](docs/ofd-engine.md)，版本规划见 [产品路线图](docs/roadmap.md)。

## 构建各平台安装包

### 1. 统信 UOS 20 离线兼容包（`compat` 档）

需要 Rust 的目标（默认 `aarch64-unknown-linux-gnu`）、`cargo-zigbuild`、Zig 和 `dpkg-deb`。

```sh
rustup target add aarch64-unknown-linux-gnu
bash packaging/build_deb.sh
# 如需 x86_64 统信/信创机：UOS_ARCH=amd64 bash packaging/build_deb.sh
sudo dpkg -i dist/pdf-ofd-pages_2.0.0_uos20_arm64.deb
pdf-ofd-pages
```

UOS 的 Wayland 会话优先使用 XWayland。窗口化时可在缩略图旁显示独立大图，移出纸面、滚动、按 Esc 或切到其他应用时关闭。XWayland 初始化失败会回退到原生 Wayland。可用 `PDF_OFD_PAGES_WINDOW_BACKEND=wayland pdf-ofd-pages` 单次选择原生 Wayland，在「诊断」中查看实际窗口后端。

### 2. 通用现代 Linux（Ubuntu / Debian / Fedora / Arch 等，`desktop` 档）

```sh
# 本机原生构建（按环境可用工具自动输出 .tar.gz、通用 .deb、.AppImage）
bash packaging/build_linux.sh

# 交叉构建并锁定 glibc 2.31 基线（兼容 Ubuntu 20.04+ / Debian 11+ 等主流发行版）
LINUX_ARCH=amd64 USE_ZIGBUILD=1 bash packaging/build_linux.sh
LINUX_ARCH=arm64 USE_ZIGBUILD=1 bash packaging/build_linux.sh
```

脚本会在 `dist/` 下按工具可用性输出：

- `dist/pdf-ofd-pages_<版本>_linux_<架构>.tar.gz`（通用便携包）
- `dist/pdf-ofd-pages_<版本>_linux_<架构>.deb`（通用 `.deb`，GPU 库作为推荐项，无显卡也可安装并自动回退软件渲染）
- `dist/pdf-ofd-pages_<版本>_linux_<架构>.AppImage`（需本机存在 `appimagetool` 或通过 `APPIMAGETOOL` 指定）

### 3. macOS 应用包与 DMG（`desktop` 档）

在 macOS 上直接执行打包脚本（仅依赖系统自带的 `sips`、`iconutil`、`codesign`、`hdiutil`）：

```sh
bash packaging/build_macos.sh
# 构建 Intel 版本：MACOS_ARCH=x86_64 bash packaging/build_macos.sh
```

脚本会在 `dist/` 下生成：

- `dist/PDF与OFD页面整理.app`（已进行 ad-hoc 签名，可直接双击或 `open` 启动）
- `dist/pdf-ofd-pages_<版本>_macos_<架构>.dmg`（内置 `/Applications` 快捷方式，可拖入「应用程序」安装）

如需使用开发者证书签名，可在执行前设置 `CODESIGN_IDENTITY`。

### 4. Windows 便携版与安装程序（`desktop` 档）

在 Windows（PowerShell）中执行：

```powershell
pwsh packaging/build_windows.ps1
# 构建 ARM64 版本：pwsh packaging/build_windows.ps1 -Arch arm64
```

脚本会在 `dist/` 下生成：

- `dist/pdf-ofd-pages_<版本>_windows_<架构>_portable.zip`（绿色便携版，解压即用）
- `dist/pdf-ofd-pages_<版本>_windows_<架构>_setup.exe`（若已安装 Inno Setup 6，自动生成支持单用户安装和「打开方式」注册的安装程序）

### 5. GitHub Actions 自动构建与发布

- 每次推送到 `main` 或发起 PR 时，[ci.yml](.github/workflows/ci.yml) 会自动在 macOS、Linux、Windows 上验证测试与 Clippy（含 `desktop` 与 `compat` 双档位）。
- 推送 `v*` 标签（或手动触发 [release.yml](.github/workflows/release.yml)）会自动构建全部平台产物并发布到 GitHub Releases。

## 许可证

应用源码采用 [Apache-2.0](LICENSE)。依赖及随附资源的署名见 [NOTICE](NOTICE)。

本项目从 Rust 版 `2.0.0-alpha.12`（`ea5c6bfe8861f7f7c9a0dd9d1dd7ee07c38d0ee1`）的源码快照独立建立。
