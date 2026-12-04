# pdf-ofd-pages（PDF 与 OFD 页面整理）

基于 Rust 与 Slint 的轻量跨平台页面整理小工具，面向统信 UOS V20 ARM64，同时支持 macOS。专注丝滑打开 PDF / OFD、快速平铺与悬停大图预览，以及选页提取（后续规划旋转、拖拽排序等页面级操作）并导出为 PDF 或原生 OFD。原生 OFD 导出支持保留所选页面所在文档体的附件和有效跳转。

[![Made with Slint](https://raw.githubusercontent.com/slint-ui/slint/master/logo/MadeWithSlint-logo-whitebg.png)](https://slint.dev/)

## 构建和运行

```sh
cargo run --locked
cargo test --locked
cargo clippy --locked --all-targets -- -D warnings
```

首次构建需要获取 Cargo 依赖。OFD 引擎的来源、固定版本和回归流程见 [OFD 引擎与对标](docs/ofd-engine.md)。

## 构建 UOS 安装包

需要 Rust 的 `aarch64-unknown-linux-gnu` 目标、`cargo-zigbuild`、Zig 和 `dpkg-deb`。

```sh
rustup target add aarch64-unknown-linux-gnu
bash packaging/build_deb.sh
sudo dpkg -i dist/pdf-ofd-pages_2.0.0~alpha.12_arm64.deb
pdf-ofd-pages
```

UOS 的 Wayland 会话优先使用 XWayland。窗口化时可在缩略图旁显示独立大图，移出纸面、滚动、按 Esc 或切到其他应用时关闭。XWayland 初始化失败会回退到原生 Wayland。可用 `PDF_OFD_PAGES_WINDOW_BACKEND=wayland pdf-ofd-pages` 单次选择原生 Wayland，在「诊断」中查看实际窗口后端。

## 构建 macOS 应用包与 DMG

在 macOS 上直接执行打包脚本（仅依赖系统自带的 `sips`、`iconutil`、`codesign`、`hdiutil`）：

```sh
bash packaging/build_macos.sh
```

脚本会在 `dist/` 下生成：

- `dist/PDF与OFD页面整理.app`（已进行 ad-hoc 签名，可直接双击或 `open` 启动）
- `dist/pdf-ofd-pages_<版本>_macos_<架构>.dmg`（内置 `/Applications` 快捷方式，可拖入「应用程序」安装）

如需使用开发者证书签名，可在执行前设置 `CODESIGN_IDENTITY`。

## 许可证

应用源码采用 [Apache-2.0](LICENSE)。依赖及随附资源的署名见 [NOTICE](NOTICE)。

本项目从 Rust 版 `2.0.0-alpha.12`（`ea5c6bfe8861f7f7c9a0dd9d1dd7ee07c38d0ee1`）的源码快照独立建立。
