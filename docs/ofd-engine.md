# OFD 引擎与对标

应用通过 Cargo 使用 [specialhua/ofdrw-rs](https://github.com/specialhua/ofdrw-rs)，锁定 `1dea66e772841b12d831c448f032c73dc0dda080`。它负责读取 OFD、获取页面尺寸、渲染像素、转换 PDF 和校验资源引用。应用负责缩略图调度、选页、界面交互及导出流程。

## Java 参考和联调

Java OFDRW 2.5.3 是读取、渲染和转换的对照。样本、基准脚本和差异报告由引擎仓库维护。 [引擎基准说明](https://github.com/specialhua/ofdrw-rs/blob/perf/tools/baseline/README.md)

1. 在引擎仓库修复并运行回归测试。渲染变化用同样的公开样本、字体和分辨率对比。
2. 用本地 `ofdrw-rs` 检出与应用联调。验证后将引擎改动提交到 fork，再更新应用 `crates/app/Cargo.toml` 的 `rev` 和 `Cargo.lock`。
3. 在应用重新跑测试、打包 UOS ARM64 安装包，并在真机上检查预览及 PDF、OFD 导出。
