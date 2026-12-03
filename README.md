# PDF 与 OFD 页面提取工具

面向统信 UOS V20 ARM64 的 Rust 桌面工具。打开 PDF 或 OFD 后，可浏览缩略图、悬停查看大图，勾选页面或输入页码范围，再将所选页面导出为 PDF。原生 OFD 导出支持保留所选页面所在文档体的附件和有效跳转。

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
sudo dpkg -i dist/pdf-ofd-extractor-next_2.0.0~alpha.12_arm64.deb
pdf-ofd-extractor-next
```

UOS 的 Wayland 会话优先使用 XWayland。窗口化时可在缩略图旁显示独立大图，移出纸面、滚动、按 Esc 或切到其他应用时关闭。XWayland 初始化失败会回退到原生 Wayland。可用 `PDF_EXTRACTOR_WINDOW_BACKEND=wayland pdf-ofd-extractor-next` 单次选择原生 Wayland，在「诊断」中查看实际窗口后端。

## 许可证

应用源码采用 [Apache-2.0](LICENSE)。依赖及随附资源的署名见 [NOTICE](NOTICE)。

本项目从 Rust 版 `2.0.0-alpha.12`（`ea5c6bfe8861f7f7c9a0dd9d1dd7ee07c38d0ee1`）的源码快照独立建立。
