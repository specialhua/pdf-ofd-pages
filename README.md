# pdf-ofd-pages（PDF 与 OFD 页面整理）

[![Made with Slint](https://raw.githubusercontent.com/slint-ui/slint/master/logo/MadeWithSlint-logo-whitebg.png)](https://slint.dev/)

## 1. 简介

**pdf-ofd-pages** 是一款基于 **Rust + Slint** 构建的轻量级跨平台 PDF / OFD 页面整理桌面工具，覆盖 **macOS、Windows、通用现代 Linux** 与 **统信 UOS V20（离线兼容）**。

### 架构与性能优势

- **原生轻量，拒绝臃肿**：纯 Rust 原生二进制，无 Electron、无浏览器内核、无 JVM 运行时。全平台安装包仅 **14 ~ 22 MB**，完全离线运行，不上传任何文档。
- **双引擎直出像素**：
  - **PDF**：由纯 Rust 的 `hayro` 光栅化渲染、`lopdf` 负责页面树裁剪、重排与 `/Rotate` 写入；
  - **OFD**：由持续对标 Java 版 OFDRW 的 [specialhua/ofdrw-rs](https://github.com/specialhua/ofdrw-rs) 驱动，通过 `page_rgba` 直出白底像素（省去 PNG 编解码开销，单页提速约 40%），并支持原生 OFD 子集重建与无损页面刚体旋转。
- **视口虚拟化 + 零重绘整理**：
  - 网格仅挂载当前可见页，后台多核线程池按视口优先级并发渲染，滚动防抖与相邻行预取保证大文档流畅滑动；
  - 缩略图与大图缓存按**原页索引**键控——旋转页面与拖拽调序直接在内存中复用像素，**零重复光栅化**，百页文档操作瞬间响应。
- **双档位共码分层**：同一套源码通过 Cargo Feature 兼顾桌面极致体验与信创离线底线——`desktop` 档启用 FemtoVG GPU 加速（带软件渲染兜底）与多核大缓存；`compat` 档面向统信 UOS 20，采用纯软件渲染、保守内存策略并锁定 `glibc 2.28`。

### 实测数据

| 场景 | 测试样本 | 实测表现 | 说明 |
| :--- | :--- | :--- | :--- |
| **大体积 PDF 打开与首页渲染** | `rust.pdf`（《Rust 程序设计语言》中文版，**27 MB / 665 页**） | **14 ~ 26 ms** | Apple Silicon macOS，`--selftest` 144 DPI 打开全书 + 首页完整渲染并输出 PNG |
| **OFD 引擎单页渲染基线** | 公开电子发票 / 数科版式文档（144 DPI） | **10 ms / 56 ms** | `ofdrw-rs` `page_rgba` 基线实测（[引擎基准说明](https://github.com/specialhua/ofdrw-rs/blob/perf/tools/baseline/README.md)） |
| **安装包体积（v2.0.0）** | macOS ARM64 / Windows x64 / UOS 20 ARM64 | **19.4 / 16.3 / 14.6 MB** | 内置 Noto CJK 兜底字体，无需外部运行环境 |

---

## 2. 功能

- **极速浏览与高清预览**
  - 按文件内容魔数自动识别 PDF / OFD（不依赖扩展名），支持混合尺寸与横竖混排页面。
  - 自定义每行显示列数（1 ~ 20 列），同行页面底部控件自动齐平，横向或较矮页面在画布内垂直居中。
  - 鼠标悬停纸面自动弹出**窗口外独立高清大图**（支持多屏与高分屏 DPI；受限环境自动回退窗内悬浮层），移开、滚动、按 `Esc` 或切换窗口即时关闭。
- **灵活选页**
  - 支持单击切换、`Shift + 点击` 连续区间选页，以及页码范围表达式追加（如 `1-3, 5, 8～10`，兼容中英文标点与波浪号）。
  - 一键 `追加`、`全选`、`反选`、`清空`，实时显示已选页数。
- **无损页面整理**
  - **刚体旋转**：支持单页或批量顺/逆时针 90° 旋转，整页连同文字、图形、图片、批注作为一个整体旋转，不破坏文稿原始排布。
  - **拖拽排序**：按住缩略图直接拖动调整页序，带直观插入位置指示线。
  - **移除与历史记录**：支持单页移除、批量移除所选页，内置 64 步**撤销（Undo）/ 重做（Redo）**与一键**还原原序**。
- **双格式高质量导出**
  - **导出 PDF**：保留自定义页序、`/Rotate` 角度与继承页面属性，原子写盘且防止覆盖源文件（含硬链接检测）；非签章 OFD 导 PDF 先子集化再转换，大文档显著提速。
  - **导出原生 OFD**：完整保留自定义页序、刚体旋转（联动 `ofdrw-rs::rotate_page`，共享模板自动克隆隔离）、附件及有效书签/大纲/跳转，导出前执行 `validate_references()` 引用完整性校验；含电子签章或完整性清单的 OFD 自动提示导出为 PDF。
- **内置诊断面板**
  - 应用内「诊断」页实时展示版本号、构建档位、窗口后端、渲染模式、缩略图耗时中位数、预览耗时与系统可用中文字体清单。

---

## 3. 截图

> 以下为 **macOS（v2.0.0）** 实机截图，Windows / 通用 Linux / 统信 UOS 20 真机截图将在后续版本补充。

### 主窗口（665 页 PDF 平铺网格与三分区工具栏）

![macOS 主程序窗口](docs/screenshots/主程序窗口.png)

### 悬停独立高清大图预览与单页淡入操作栏

![macOS 悬停大图预览](docs/screenshots/大图预览.png)

---

## 4. 使用

### 下载与安装

前往 [GitHub Releases](https://github.com/specialhua/pdf-ofd-pages/releases) 下载对应平台安装包（附 `SHA256SUMS.txt` 校验）：

- **macOS**：下载 `*_macos_arm64.dmg`（Apple Silicon）或 `*_macos_x86_64.dmg`（Intel），拖入「应用程序」即可。
- **Windows**：下载 `*_windows_x64_setup.exe`（默认当前用户安装，自动注册 `.pdf` / `.ofd` 右键「打开方式」而不抢占默认阅读器），或使用绿色免安装的 `*_windows_x64_portable.zip`。
- **通用现代 Linux**：提供 `*_linux_amd64.deb`、`*_linux_arm64.deb`、`*_linux_x86_64.AppImage` 及便携 `.tar.gz`。
- **统信 UOS V20（ARM64 离线兼容版）**：下载 `*_uos20_arm64.deb` 并执行：
  ```sh
  sudo dpkg -i pdf-ofd-pages_2.0.1_uos20_arm64.deb
  pdf-ofd-pages
  ```

### 基本操作与快捷键

1. 点击左上角 **「打开文件」**（或在命令行传入文件路径 `pdf-ofd-pages /path/to/file.ofd`）。
2. 鼠标指向缩略图时，页面底部会在居中页码前淡入勾选框，右侧淡入 **左旋 / 删除 / 右旋** 图标；停留片刻自动弹出高清大图预览。
3. 直接按住缩略图拖拽即可调整顺序；使用左上角图标栏对所选页批量旋转、移除、撤销、重做或还原。
4. 点击右下角 **「导出 PDF」** 或 **「导出 OFD」**：已勾选页面时导出所选页；若未勾选但已做过旋转、调序或删页，直接导出整理后的全部页面。

| 快捷键 / 操作 | 说明 |
| :--- | :--- |
| `点击纸面` / `勾选框` | 切换单页选中状态 |
| `Shift + 点击` | 连续区间选页 |
| `按住纸面拖拽` | 调整页面顺序 |
| `Ctrl + Z` / `Cmd + Z` | 撤销上一步整理操作 |
| `Ctrl + Shift + Z` / `Cmd + Shift + Z` / `Ctrl + Y` | 重做整理操作 |
| `Ctrl + A` / `Cmd + A` | 全选所有页面（焦点不在页码输入框时） |
| `Esc` | 关闭大图预览或取消当前拖拽 |

### 运行时环境变量与命令行自检

- `PDF_OFD_PAGES_RENDERER=software`：在 `desktop` 档遇到异常显卡驱动或远程桌面时，强制回退纯软件渲染。
- `PDF_OFD_PAGES_WINDOW_BACKEND=wayland`：在 Linux / UOS 会话中单次强制使用原生 Wayland（默认 UOS 优先 XWayland 以支持独立大图窗，初始化失败自动回退 Wayland）。
- `pdf-ofd-pages --selftest [输出目录 文件...]`：无界面输出环境诊断报告，可选逐个渲染首页 PNG 并打印耗时，便于离线排障。

---

## 5. 开发

### 构建档位（Feature 分层）

| 档位 | Cargo 参数 | 适用平台 | 特性 |
| :--- | :--- | :--- | :--- |
| **`desktop`（默认）** | 默认开启 | macOS / Windows / 主流 Linux | FemtoVG GPU 加速（支持软渲回退）、多核并发缩略图（2~8 线程）、大缓存与相邻行预取 |
| **`compat`** | `--no-default-features --features compat` | 统信 UOS 20 / 离线受限 Linux | 纯软件渲染（零显卡驱动依赖）、保守线程与缓存上限、锁定 `glibc 2.28` 与 `xz` 压缩 `.deb` |

### 本地开发与测试

工作区在 [Cargo.toml](Cargo.toml) 中已为 `dev` 模式的第三方渲染依赖开启 `opt-level = 2`，兼顾快速增量编译与流畅的本地预览体验。

```sh
# 本地运行（desktop 档，默认）
cargo run --locked
cargo run --locked -- /path/to/sample.pdf

# 通用桌面版测试与静态检查
cargo test --locked
cargo clippy --locked --all-targets -- -D warnings

# UOS 兼容版测试与静态检查
cargo test --locked --no-default-features --features compat
cargo clippy --locked --all-targets --no-default-features --features compat -- -D warnings
```

### 各平台打包

```sh
# 1. 统信 UOS 20 离线兼容包（compat 档，需 cargo-zigbuild / Zig / dpkg-deb）
rustup target add aarch64-unknown-linux-gnu
bash packaging/build_deb.sh
# x86_64 信创机：UOS_ARCH=amd64 bash packaging/build_deb.sh

# 2. 通用现代 Linux（desktop 档，按环境输出 .tar.gz / .deb / .AppImage）
bash packaging/build_linux.sh
# 交叉构建并锁定 glibc 2.31 基线：
LINUX_ARCH=amd64 USE_ZIGBUILD=1 bash packaging/build_linux.sh
LINUX_ARCH=arm64 USE_ZIGBUILD=1 bash packaging/build_linux.sh

# 3. macOS 应用包与 DMG（desktop 档，仅依赖系统自带工具；可用 CODESIGN_IDENTITY 指定证书）
bash packaging/build_macos.sh
# Intel 版本：MACOS_ARCH=x86_64 bash packaging/build_macos.sh
```

```powershell
# 4. Windows 便携包与 Inno Setup 6 安装程序（desktop 档）
pwsh packaging/build_windows.ps1
# ARM64 版本：pwsh packaging/build_windows.ps1 -Arch arm64
```

### CI / Release 与文档索引

- 推送 `main` 或发起 PR 自动运行 [ci.yml](.github/workflows/ci.yml)（macOS / Linux / Windows 双档测试与 Clippy）。
- 推送 `v*` 标签（或手动触发 [release.yml](.github/workflows/release.yml)）自动构建全平台安装包并发布 GitHub Releases。
- **OFD 引擎联动规范**：跟随 Java 版 OFDRW 演进与 `ofdrw-rs` 联调流程见 [docs/ofd-engine.md](docs/ofd-engine.md)。
- **版本路线图**：`v2.0.0`、`v2.0.x` 与 `v2.1.0` 规划见 [docs/roadmap.md](docs/roadmap.md)。

---

## 6. 项目结构

```text
pdf-ofd-pages/
├── Cargo.toml                   # Workspace 配置（dev 第三方依赖 -O2，release thin LTO + strip）
├── Cargo.lock                   # 锁定全部依赖与 ofdrw-rs 精确 commit
├── crates/app/
│   ├── Cargo.toml               # desktop / compat feature 分层与平台依赖
│   ├── build.rs                 # Slint UI 编译与 Windows 图标/版本资源嵌入
│   ├── ui/
│   │   └── main.slint           # 主窗口三分区工具栏、网格卡片、悬停淡入栏与独立预览窗
│   └── src/
│       ├── main.rs              # 入口、--selftest、后台任务线程、预览像素缓存与内存旋转
│       ├── document.rs          # 统一 PDF (hayro) / OFD (ofdrw) 文档抽象与拟合 DPI
│       ├── pages.rs             # 有序页面整理模型（旋转、移动、删除、Shift 连选、Undo/Redo）
│       ├── browser.rs           # 视口虚拟化调度、缩略图旋转缓存、拖拽排序与快捷键绑定
│       ├── grid.rs              # 动态行高、同行统一画布高度与拖拽命中计算
│       ├── thumbnails.rs        # PDF / OFD 统一多核缩略图渲染线程池
│       ├── screen_preview.rs    # 窗口外独立高清大图定位与跨平台适配
│       ├── extract.rs           # PDF 重排/旋转导出（含 OFD 子集提速路径）与原子写盘
│       ├── ofd_subset.rs        # 原生 OFD 子集裁剪、页序重排与联动 rotate_page 刚体旋转
│       ├── fonts.rs             # 系统字体扫描、Face 缓存与内嵌 Noto CJK 兜底字体
│       ├── window_backend.rs    # 渲染档位识别、环境变量覆盖与 UOS XWayland/Wayland 策略
│       └── report.rs            # 环境与耗时诊断报告生成
├── assets/fonts/                # 内嵌 Noto Sans / Serif CJK SC 兜底字体（OFL）
├── icons/                       # 多分辨率 PNG 与 Windows .ico 应用图标
├── packaging/                   # UOS .deb / 通用 Linux / macOS .dmg / Windows .iss 打包脚本
├── docs/
│   ├── ofd-engine.md            # OFD 引擎锁定版本与 Java OFDRW 对标联动规范
│   ├── roadmap.md               # 产品版本路线图
│   └── screenshots/             # 应用界面截图
└── .github/workflows/           # ci.yml 与 release.yml 自动化流水线
```

## 许可证

应用源码采用 [Apache-2.0](LICENSE)。第三方依赖及随附资源的署名见 [NOTICE](NOTICE)。

本项目从 Rust 版 `2.0.0-alpha.12`（`ea5c6bfe8861f7f7c9a0dd9d1dd7ee07c38d0ee1`）的源码快照独立演进。
