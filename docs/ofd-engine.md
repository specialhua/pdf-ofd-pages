# OFD 引擎与对标联动规范

应用通过 Cargo 依赖 [specialhua/ofdrw-rs](https://github.com/specialhua/ofdrw-rs)（当前锁定 `963ea4d5ea81854e1570dcf01a936f01a14f22a9`，跟踪 `perf` 分支）。

## 职责边界

- **`ofdrw-rs`（引擎层）**：负责 OFD 容器解析、页面尺寸读取、像素渲染（`page_rgba`）、OFD 转 PDF、引用校验（`validate_references`），以及标准级页面变换能力（如无损刚体旋转 `rotate_page`、页序重排、模板/批注/跳转同步维护）。
- **`pdf-ofd-pages`（应用层）**：负责缩略图调度与缓存、多核/双档位适配、页面整理交互（选页、旋转、拖拽排序、撤销/重做）以及子集裁剪与导出流程。

## 跟随 Java 版 OFDRW 演进与联调流程

Java 版 OFDRW（当前基线对标 2.5.3，持续跟随新版本）是 OFD 标准解析、渲染保真度、性能与特性覆盖的参照系。样本、基准脚本与差异报告由引擎仓库维护：[引擎基准说明](https://github.com/specialhua/ofdrw-rs/blob/perf/tools/baseline/README.md)。

1. **上游同步与能力沉淀**：当 Java 版 OFDRW 或上游 `ofdrw-rs` 在渲染性能、OFD 标准覆盖度（如复杂渐变、字体回退、批注、加密、多文档合并等）有进展，或本应用需要新的 OFD 规范级操作时，优先在 `specialhua/ofdrw-rs` 实现并补充单元测试与像素等价回归测试。
2. **基线核对**：在引擎仓库使用公开样本、字体和固定分辨率跑回归测试与基准，确保渲染质量不回退、性能有可量化收益。
3. **锁定升级**：将验证后的引擎改动提交到 `specialhua/ofdrw-rs` 的 `perf` 分支，再更新本仓库 [crates/app/Cargo.toml](../crates/app/Cargo.toml) 的 `rev` 与 `Cargo.lock`。
4. **应用双档回归**：在本仓库运行 `desktop` 与 `compat` 两套档位的测试、Clippy 和安装包构建，并在真机验证预览与 PDF/OFD 导出结果。
