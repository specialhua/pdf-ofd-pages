# pdf-ofd-pages (PDF and OFD Page Organizer)

[![Release](https://img.shields.io/github/v/release/specialhua/pdf-ofd-pages?style=flat-square&logo=github&color=blue)](https://github.com/specialhua/pdf-ofd-pages/releases/latest)
[![Platforms: macOS, Windows and Linux, including Xinchuang builds](https://img.shields.io/badge/platform-macOS%20%7C%20Windows%20%7C%20Linux%20%28incl.%20Xinchuang%29-555555?style=flat-square)](#4-download-and-installation)
![Rust](https://img.shields.io/badge/Rust-000000?style=flat-square&logo=rust&logoColor=white)
![PDF | OFD](https://img.shields.io/badge/format-PDF%20%7C%20OFD-e05d44?style=flat-square)
![100% Offline](https://img.shields.io/badge/privacy-100%25%20Offline-2ea44f?style=flat-square)
[![License: Apache-2.0](https://img.shields.io/badge/license-Apache--2.0-blue?style=flat-square)](LICENSE)

[简体中文](README.md) · **English**

## 1. Overview

At work, I often need to extract, rotate, or remove pages from PDF and OFD files. I didn’t want to install a full-featured reader like Foxit, 数科, or 书生 just for that, so I built this little page organizer. My goal was to keep it **small and a pleasure to use**.

If it helps you too, I’ll be delighted.

The app runs on macOS, Windows, and Linux. [Compatibility packages](#4-download-and-installation) are available for Chinese Linux desktops such as UnionTech UOS V20. All document processing happens locally. The app runs offline.

## 2. Features

- **Open with a right-click** — Right-click a PDF or OFD file and choose pdf-ofd-pages from the **Open With** menu. I hope you barely notice it in your app list, yet find it right there when you need it.
- **Single-column reading** — Set the column count to 1 to scroll continuously through pages fitted to the window width. Hover previews stay hidden, but you can still open a full-page preview.
- **Hover preview** — In a multi-column layout, move the pointer over a thumbnail to see a larger preview. Move away to dismiss it.
- **Zoom** — Point to a page and press Space or click the middle mouse button to open a full-page preview. Use the scroll wheel to zoom. Press Space or middle-click again to exit.
- **Selection** — Check individual pages, Shift-click to select a range, or enter page numbers such as `1-3, 5, 8-10`.
- **Editing** — Rotate or remove one or more pages, drag to reorder, undo or redo edits, or restore the original page order and orientation.
- **Scroll while dragging** — In either layout, keep holding the page and scroll with the mouse wheel or trackpad. Release it at the desired position.
- **Export** — Save a PDF as PDF or an OFD as OFD or PDF. Checked pages are exported in their current order. If no pages are checked and you’ve rotated, removed, or reordered pages, all remaining pages are exported. The original file stays unchanged.

> **Digital signatures** — Saving a signed OFD as a new OFD removes the original digital signatures from the copy. Seals on exported pages remain as static images only. The original signatures cannot be verified in the new file.

### What’s new in v2.1.7

Set the column count to 1 for continuous reading. Scroll while dragging a page, then release it to see it slide into place. After scrolling, you can press Space or middle-click to enlarge the page under the pointer without moving the mouse. Click the question mark in the lower left for a guide to keyboard and mouse controls.

## 3. Screenshots

<table>
  <tr>
    <td colspan="2" align="center">
      <strong>Main window</strong><br />
      <img src="docs/screenshots/主程序窗口.webp" alt="Main window" width="100%" />
    </td>
  </tr>
  <tr>
    <td align="center" width="50%">
      <strong>Hover preview</strong><br />
      <img src="docs/screenshots/大图预览.webp" alt="Hover preview" width="100%" />
    </td>
    <td align="center" width="50%">
      <strong>Full-page preview with zoom</strong><br />
      <img src="docs/screenshots/支持放大预览.webp" alt="Full-page preview with zoom" width="100%" />
    </td>
  </tr>
  <tr>
    <td align="center" width="50%">
      <strong>Preview and restore removed pages</strong><br />
      <img src="docs/screenshots/删除页面预览.webp" alt="Preview and restore removed pages" width="100%" />
    </td>
    <td align="center" width="50%">
      <strong>OFD export warning</strong><br />
      <img src="docs/screenshots/ofd导出预警.webp" alt="OFD export warning" width="100%" />
    </td>
  </tr>
</table>

## 4. Download and installation

Choose a package for your platform from [GitHub Releases](https://github.com/specialhua/pdf-ofd-pages/releases).

- **macOS** — Choose `arm64` for Apple silicon or `x86_64` for Intel. Open the `.dmg` and drag the app into Applications. The app uses an ad hoc signature and has not been notarized by Apple. If macOS blocks the first launch, dismiss the alert. If you trust the download, go to System Settings → Privacy & Security, click Open Anyway, and confirm. See [Apple’s instructions](https://support.apple.com/en-us/102445).
- **Windows x64** — Choose the `.exe` installer or the portable `.zip` archive.
- **Linux** — Both amd64 and arm64 builds are available as `.deb` and `.tar.gz` files. An AppImage is also available for x86_64.
- **Xinchuang Linux desktops** — On DEB-based systems, run `dpkg --print-architecture` and `getconf GNU_LIBC_VERSION`. Use the table below to choose a software-rendered build. Testing on physical hardware is still pending for Kylin Desktop and newly added architectures.

| dpkg architecture | Filename suffix | Minimum glibc | Intended systems |
| --- | --- | --- | --- |
| `arm64` | `_uos20_arm64.deb` | 2.28 | UnionTech UOS V20 on ARM64 systems such as Phytium and Kunpeng |
| `amd64` | `_compat_amd64.deb` | 2.28 | x86-64 systems such as Hygon and Zhaoxin |
| `loong64` | `_compat_experimental_loong64.deb` | 2.36 | Experimental LoongArch build requiring the New World LP64D ABI, LSX and a Linux 5.19-compatible userspace interface |

On Loongson hardware, `loongarch64` in the output of `uname -m` alone does not establish compatibility. The package does not support Old World LoongArch or MIPS systems. Do not force installation across architectures.

## 5. Development

### Dependencies and build targets

- **PDF** — `hayro` 0.9.0 renders thumbnails and larger previews. `lopdf` 0.46.0 extracts and reorders pages and writes rotation angles.
- **OFD** — [specialhua/ofdrw-rs](https://github.com/specialhua/ofdrw-rs) parses, renders, and converts OFD files. [OFDRW for Java](https://github.com/ofdrw/ofdrw) 2.5.3 is the reference implementation. See the [OFD engine notes](docs/ofd-engine.md) for the pinned revision and upgrade process.
- **Builds** — The default feature is `desktop`. Standard Linux releases target glibc 2.31. Xinchuang builds use the `compat` feature and software rendering. See the table above for glibc requirements.

To build test packages without a local cross-compilation toolchain, run the [Release workflow](.github/workflows/release.yml) manually in GitHub Actions, select a branch, and download the artifacts. Only `v*` tags trigger publication. The workflow unpacks compatibility builds and runs `--selftest` to check headless startup, using QEMU for ARM64 and LoongArch64. If the experimental LoongArch job fails, other packages can still ship.

Historical benchmarks at 144 DPI on an Apple silicon Mac recorded 14–26 ms to open a 27 MB, 665-page PDF and render its first page in the self-test. The OFD engine rendered a single page in 10 ms for an electronic invoice and 56 ms for a sample from 数科. See the [OFD engine benchmarks](https://github.com/specialhua/ofdrw-rs/blob/perf/tools/baseline/README.md).

### Run and test locally

```sh
cargo run --locked
cargo test --locked
cargo test --locked --no-default-features --features compat
```

To assess scrolling performance, use `cargo run --release --locked`. Scroll continuously, then open Diagnostics (诊断信息) in the lower left. It shows scroll callback times, skipped model refreshes, and frame intervals when supported by the renderer. Input timing affects these intervals, so they cannot directly measure the dropped-frame rate.

Run `cargo test --release --locked scroll_hot_path_benchmark -- --ignored --nocapture` to compare scrolling in the original order, after canceling a drag, after one or more reorderings, and after undoing an edit. The benchmark uses a fixed window size and cached mock pages. It excludes document decoding and GPU rendering.

See [packaging/](packaging/) for build scripts and the [roadmap](docs/roadmap.md) for future plans.

## 6. Project structure

```text
pdf-ofd-pages/
├── .github/
│   └── workflows/
│       ├── ci.yml                # Run tests and code checks
│       └── release.yml           # Build and publish release packages
├── .gitignore                    # Files excluded from version control
├── Cargo.toml                    # Workspace configuration
├── Cargo.lock                    # Locked dependency versions
├── README.md                     # Chinese README
├── README.en.md                  # English README
├── LICENSE                       # Application source license
├── NOTICE                        # Third-party notices
├── assets/
│   └── fonts/                    # Fallback fonts for Chinese text
│       ├── NotoSansCJKsc-Regular.otf
│       ├── NotoSerifCJKsc-Regular.otf
│       └── OFL.txt               # Font license
├── crates/
│   └── app/                      # Desktop application
│       ├── Cargo.toml            # Version, dependencies and features
│       ├── build.rs              # Build the UI and embed Windows resources
│       ├── src/
│       │   ├── main.rs           # Start the app and connect open, preview and export actions
│       │   ├── document.rs       # Open PDFs and OFDs, read page geometry and render previews
│       │   ├── browser.rs        # Handle clicks, dragging, shortcuts and preview requests
│       │   ├── pages.rs          # Track selection and edits, including undo and redo
│       │   ├── grid.rs           # Lay out thumbnails and calculate drop positions
│       │   ├── thumbnails.rs     # Prioritize visible pages for background rendering
│       │   ├── thumb_codec.rs    # Compress and decode cached thumbnails
│       │   ├── screen_preview.rs # Position and dismiss the hover preview
│       │   ├── extract.rs        # Export pages and prevent overwriting the source
│       │   ├── ofd_seal.rs       # Extract seal images, including cross-page and nested OFD seals
│       │   ├── ofd_subset.rs     # Build a new OFD, flatten seals and update resource references
│       │   ├── fonts.rs          # Find substitutes for missing fonts
│       │   ├── macos_open.rs     # Handle Finder’s Open With and drops onto the Dock icon
│       │   ├── window_backend.rs # Choose a window backend
│       │   ├── memory.rs         # Release unused memory
│       │   ├── perf.rs           # Optional performance logging
│       │   └── report.rs         # Collect diagnostics and self-test data
│       └── ui/
│           └── main.slint        # Main window, toolbar, page grid and preview windows
├── docs/
│   ├── ofd-engine.md             # OFD engine baseline and update process
│   ├── roadmap.md                # Release history and plans
│   └── screenshots/              # Screenshots shared by both READMEs
│       ├── 主程序窗口.webp
│       ├── 大图预览.webp
│       ├── 支持放大预览.webp
│       ├── ofd导出预警.webp
│       └── 删除页面预览.webp
├── icons/                        # Application icons
│   ├── pdf-ofd-pages-16.png
│   ├── pdf-ofd-pages-24.png
│   ├── pdf-ofd-pages-32.png
│   ├── pdf-ofd-pages-48.png
│   ├── pdf-ofd-pages-64.png
│   ├── pdf-ofd-pages-128.png
│   ├── pdf-ofd-pages-256.png
│   ├── pdf-ofd-pages-512.png
│   ├── pdf-ofd-pages-1024.png
│   └── pdf-ofd-pages.ico          # Windows icon
├── licenses/                     # Bundled third-party licenses and notices
│   ├── LicenseRef-Slint-Royalty-free-2.0.md
│   └── ofdrw-rs-NOTICE
└── packaging/
    ├── build_deb.sh              # Build compatibility packages for Linux
    ├── build_linux.sh            # Build standard Linux packages
    ├── build_macos.sh            # Build the macOS app and disk image
    ├── build_windows.ps1         # Build the Windows installer and portable archive
    ├── pdf-ofd-pages.desktop     # Linux desktop entry
    └── windows.iss               # Windows installer and file associations
```

## Community

- [LINUX DO](https://linux.do/) — A Chinese-language tech community

## License

The application source is licensed under [Apache-2.0](LICENSE). See [NOTICE](NOTICE) for third-party dependencies and bundled resources.

This project has developed independently since the Rust `2.0.0-alpha.12` source snapshot (`ea5c6bfe8861f7f7c9a0dd9d1dd7ee07c38d0ee1`).
