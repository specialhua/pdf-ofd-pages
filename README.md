# pdf-ofd-pages（PDF 与 OFD 页面整理）

[![Release](https://img.shields.io/github/v/release/specialhua/pdf-ofd-pages?style=flat-square&logo=github&color=blue)](https://github.com/specialhua/pdf-ofd-pages/releases/latest)
[![Platform: macOS | Windows | Linux（含信创兼容版）](https://img.shields.io/badge/platform-macOS%20%7C%20Windows%20%7C%20Linux%EF%BC%88%E5%90%AB%E4%BF%A1%E5%88%9B%E5%85%BC%E5%AE%B9%E7%89%88%EF%BC%89-555555?style=flat-square)](#4-下载与安装)
![Rust](https://img.shields.io/badge/Rust-000000?style=flat-square&logo=rust&logoColor=white)
![PDF | OFD](https://img.shields.io/badge/format-PDF%20%7C%20OFD-e05d44?style=flat-square)
![100% Offline](https://img.shields.io/badge/privacy-100%25%20Offline-2ea44f?style=flat-square)
[![License: Apache-2.0](https://img.shields.io/badge/license-Apache--2.0-blue?style=flat-square)](LICENSE)

**简体中文** · [English](README.en.md)

## 1. 简介

我在工作中经常需要从 PDF 或 OFD 文件里提取、旋转、删掉多余页面。这些操作我不想专门安装福昕、数科或书生等功能齐全的阅读器，于是写了这个专注于页面整理的小工具，力求**小而美**。

如果这个工具能帮到你，那就很美好了。

支持 macOS、Windows 和 Linux，并为统信 UOS V20 等信创 Linux 桌面提供[兼容包](#4-下载与安装)。文档在本机处理，应用运行无需联网。

## 2. 功能

- **右键打开**: 对 PDF 或 OFD 文档右键可选择本工具打开文件。希望平时在APP列表你都注意不到它，需要的时候他自然派上用场。
- **单列阅读**：列数设为 1 时，页面按窗口宽度连续排列。阅读时不弹出悬浮大图，仍可按空格或单击鼠标中键放大。
- **悬停预览**：多列时，把鼠标移到缩略图上即可查看大图，移开后继续浏览。
- **放大预览**：将指针移到页面上，按空格或单击鼠标中键打开整页预览。用滚轮缩放，再按空格或单击中键退出。
- **选页**：逐页勾选、`Shift + 点击` 连续选页，或输入页码范围，例如 `1-3, 5, 8～10`。
- **整理**：单页或批量旋转、移除页面，拖动页面调整顺序，支持撤销、重做和还原原始页序与方向。
- **跨页拖动**：单列和多列下都可按住页面拖动，用滚轮或触控板滚动到目标位置后松手。
- **导出**：PDF 可另存为 PDF，OFD 可另存为 OFD 或 PDF。勾选后按当前页序导出所选页。未勾选但已旋转、移除或调序时，导出全部剩余页。原文件保持不变。

> **电子签名提示**：将已签名的 OFD 另存为 OFD 时，新文件会移除原电子签名，导出页上的印章仅保留为静态图像，无法再验证原签名。

### v2.1.7 更新

把列数设为 1 即可整页阅读。按住页面拖动时，可用滚轮跨页寻找插入位置，松手后页面滑入新位置。滚动后无需移动鼠标，就能用空格或中键放大指针下的页面。点击左下角的问号可查看键盘和鼠标操作指南。

## 3. 截图

<table>
  <tr>
    <td colspan="2" align="center">
      <strong>主程序窗口</strong><br />
      <img src="docs/screenshots/主程序窗口.webp" alt="主程序窗口" width="100%" />
    </td>
  </tr>
  <tr>
    <td align="center" width="50%">
      <strong>悬停大图预览</strong><br />
      <img src="docs/screenshots/大图预览.webp" alt="悬停大图预览" width="100%" />
    </td>
    <td align="center" width="50%">
      <strong>放大预览</strong><br />
      <img src="docs/screenshots/支持放大预览.webp" alt="放大预览" width="100%" />
    </td>
  </tr>
  <tr>
    <td align="center" width="50%">
      <strong>已移除页面找回与预览</strong><br />
      <img src="docs/screenshots/删除页面预览.webp" alt="已移除页面找回与预览" width="100%" />
    </td>
    <td align="center" width="50%">
      <strong>OFD 导出风险提示</strong><br />
      <img src="docs/screenshots/ofd导出预警.webp" alt="OFD 导出风险提示" width="100%" />
    </td>
  </tr>
</table>

## 4. 下载与安装

从 [GitHub Releases](https://github.com/specialhua/pdf-ofd-pages/releases) 下载对应平台的安装包。

- **macOS**：Apple Silicon 选 `arm64`，Intel 选 `x86_64`。打开 `.dmg`，把 App 拖入「应用程序」。发布包采用临时签名，尚未经过 Apple 公证。如果首次打开时被系统拦截，先关闭提示，再前往「系统设置 → 隐私与安全性」，点按「仍要打开」并确认。[Apple 官方说明](https://support.apple.com/zh-cn/102445)
- **Windows x64**：可选 `.exe` 安装包或 `.zip` 便携版。
- **Linux**：提供 amd64 和 arm64 的 `.deb`、`.tar.gz`，x86_64 另有 AppImage。
- **信创 Linux 桌面**：在使用 DEB 的系统上运行 `dpkg --print-architecture` 和 `getconf GNU_LIBC_VERSION`，按下表选择软件渲染兼容包。银河麒麟桌面和新增架构尚待真机验证。

| dpkg 架构 | 文件名后缀 | glibc 最低版本 | 适用范围 |
| --- | --- | --- | --- |
| `arm64` | `_uos20_arm64.deb` | 2.28 | 统信 UOS V20，飞腾、鲲鹏等 |
| `amd64` | `_compat_amd64.deb` | 2.28 | 海光、兆芯等 x86-64 电脑 |
| `loong64` | `_compat_experimental_loong64.deb` | 2.36 | 龙芯实验版，仅限新世界 LP64D ABI、支持 LSX 且兼容 Linux 5.19 用户态接口的系统 |

龙芯设备仅凭 `uname -m` 显示 `loongarch64` 无法确认兼容性。旧世界 LoongArch 和 MIPS 龙芯不适用，请勿强制跨架构安装。

## 5. 开发

### 依赖与基线

- **PDF**：`hayro` 0.9.0 负责缩略图和大图渲染，`lopdf` 0.46.0 负责提取页面、重排和写入旋转角度。
- **OFD**：使用 [specialhua/ofdrw-rs](https://github.com/specialhua/ofdrw-rs) 解析、渲染和转换 OFD，以 [Java 版 OFDRW](https://github.com/ofdrw/ofdrw) 的 2.5.3 版为对标基线。引擎锁定版本和升级流程见 [OFD 引擎说明](docs/ofd-engine.md)。
- **平台**：默认构建档位为 `desktop`，通用 Linux 发布包以 glibc 2.31 为基线。信创版使用 `compat` 档位，采用软件渲染，各架构基线见上表。

在 GitHub Actions 手动运行 [Release](.github/workflows/release.yml) 并选择分支，可在云端构建和下载测试包，无需本机安装交叉编译工具。仅 `v*` 标签触发正式发布。兼容包解包后运行 `--selftest` 检查无界面启动，ARM64 和 LoongArch64 使用 QEMU。龙芯实验任务失败时跳过该包，其余平台仍可发布。

历史性能基线（144 DPI）：在 Apple Silicon macOS 上，打开一份 27 MB、665 页的 PDF 并渲染首页，自检耗时为 14–26 ms。OFD 引擎的电子发票和数科版式样本单页渲染耗时分别为 10 ms 和 56 ms。[OFD 引擎基准说明](https://github.com/specialhua/ofdrw-rs/blob/perf/tools/baseline/README.md)

### 本地运行与测试

```sh
cargo run --locked
cargo test --locked
cargo test --locked --no-default-features --features compat
```

评估滚动流畅度时建议用 `cargo run --release --locked`。连续滚动后，打开左下角的「诊断信息」可查看滚动回调耗时、跳过的模型刷新次数，以及渲染器支持时的绘制间隔。绘制间隔受输入节奏影响，不能直接换算成掉帧率。

运行 `cargo test --release --locked scroll_hot_path_benchmark -- --ignored --nocapture` 可对比原序、取消拖动、单次调序、多次调序和撤销后的滚动耗时。该测试使用固定窗口和已缓存的模拟页面，不含文档解码与 GPU 绘制。

各平台打包脚本见 [packaging/](packaging/)，后续计划见 [路线图](docs/roadmap.md)。

## 6. 项目结构

```text
pdf-ofd-pages/
├── .github/
│   └── workflows/
│       ├── ci.yml                # 自动运行测试和代码检查
│       └── release.yml           # 构建各平台安装包并发布
├── .gitignore                    # 指定哪些本地文件不提交
├── Cargo.toml                    # 项目的构建配置
├── Cargo.lock                    # 记录实际使用的依赖版本
├── README.md                     # 中文说明
├── README.en.md                  # 英文说明
├── LICENSE                       # 应用源码许可证
├── NOTICE                        # 第三方库和资源的署名
├── assets/
│   └── fonts/                    # 文档缺少字体时使用的备用中文字体
│       ├── NotoSansCJKsc-Regular.otf
│       ├── NotoSerifCJKsc-Regular.otf
│       └── OFL.txt               # 字体许可证
├── crates/
│   └── app/                      # 桌面应用
│       ├── Cargo.toml            # 应用版本、依赖和构建选项
│       ├── build.rs              # 构建界面，添加 Windows 图标和版本信息
│       ├── src/
│       │   ├── main.rs           # 启动应用，连接打开、预览和导出操作
│       │   ├── document.rs       # 打开 PDF 和 OFD，读取页数、页面尺寸并生成预览
│       │   ├── browser.rs        # 处理页面列表里的点击、拖拽、快捷键和预览请求
│       │   ├── pages.rs          # 记录选页、旋转、排序和移除，提供撤销与重做
│       │   ├── grid.rs           # 计算缩略图的排列位置和拖拽时的插入位置
│       │   ├── thumbnails.rs     # 在后台生成缩略图，优先处理屏幕上的页面
│       │   ├── thumb_codec.rs    # 压缩和还原缓存中的缩略图
│       │   ├── screen_preview.rs # 显示悬停大图，处理预览窗的位置和关闭
│       │   ├── extract.rs        # 按整理结果导出 PDF 或 OFD，防止覆盖源文件
│       │   ├── ofd_seal.rs       # 提取并裁剪电子印章外观（含骑缝章与嵌套 OFD 印章）
│       │   ├── ofd_subset.rs     # 用留下的页面生成 OFD，固化印章并整理相关资源和引用
│       │   ├── fonts.rs          # 文档缺少字体时查找合适的替代字体
│       │   ├── macos_open.rs     # 接收 Finder「打开方式」和拖到 Dock 的文件
│       │   ├── window_backend.rs # 按系统和设置选择窗口显示方式
│       │   ├── memory.rs         # 使用后释放空闲内存
│       │   ├── perf.rs           # 可选的性能日志
│       │   └── report.rs         # 收集运行环境信息，供诊断和自检使用
│       └── ui/
│           └── main.slint        # 定义主窗口、工具栏、页面网格和预览窗口
├── docs/
│   ├── ofd-engine.md             # OFD 引擎的对标基线和更新流程
│   ├── roadmap.md                # 已完成的版本改动和后续计划
│   └── screenshots/              # README 使用的界面截图
│       ├── 主程序窗口.webp
│       ├── 大图预览.webp
│       ├── 支持放大预览.webp
│       ├── ofd导出预警.webp
│       └── 删除页面预览.webp
├── icons/                        # 各尺寸的应用图标
│   ├── pdf-ofd-pages-16.png
│   ├── pdf-ofd-pages-24.png
│   ├── pdf-ofd-pages-32.png
│   ├── pdf-ofd-pages-48.png
│   ├── pdf-ofd-pages-64.png
│   ├── pdf-ofd-pages-128.png
│   ├── pdf-ofd-pages-256.png
│   ├── pdf-ofd-pages-512.png
│   ├── pdf-ofd-pages-1024.png
│   └── pdf-ofd-pages.ico          # Windows 图标
├── licenses/                     # 随软件附带的第三方许可和署名
│   ├── LicenseRef-Slint-Royalty-free-2.0.md
│   └── ofdrw-rs-NOTICE
└── packaging/
    ├── build_deb.sh              # 构建信创兼容版 .deb 安装包
    ├── build_linux.sh            # 构建通用 Linux 安装包
    ├── build_macos.sh            # 构建 macOS 应用和 .dmg 镜像
    ├── build_windows.ps1         # 构建 Windows 安装包和便携版
    ├── pdf-ofd-pages.desktop     # 配置 Linux 应用菜单中的启动项
    └── windows.iss               # 定义 Windows 安装步骤和「打开方式」
```

## 友情链接

- [LINUX DO](https://linux.do/) — 新的理想型社区

## 许可证

应用源码采用 [Apache-2.0](LICENSE)，第三方依赖和随附资源的署名见 [NOTICE](NOTICE)。

本项目从 Rust 版 `2.0.0-alpha.12`（`ea5c6bfe8861f7f7c9a0dd9d1dd7ee07c38d0ee1`）的源码快照独立演进。
