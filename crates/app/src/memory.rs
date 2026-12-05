//! 全局内存分配器配置与操作系统堆内存主动归还。
//!
//! - macOS / Windows：启用 `mimalloc` 全局分配器，降低多线程渲染堆碎片并自动向系统归还空闲页。
//! - Linux / UOS (glibc)：启动时限制 per-thread arena 数量，并在切换文档、导出完成、线程空闲后调用
//!   `malloc_trim(0)`，避免 `ptmalloc2` 将已释放内存长期滞留在 RSS 中。

#[cfg(any(target_os = "macos", target_os = "windows"))]
#[global_allocator]
static GLOBAL: mimalloc::MiMalloc = mimalloc::MiMalloc;

pub fn init() {
    #[cfg(all(target_os = "linux", target_env = "gnu"))]
    unsafe {
        // 限制 glibc ptmalloc2 arena 数量，抑制多核并发渲染导致的堆碎片与虚高 RSS。
        libc::mallopt(libc::M_ARENA_MAX, 2);
    }
}

pub fn trim() {
    #[cfg(all(target_os = "linux", target_env = "gnu"))]
    unsafe {
        libc::malloc_trim(0);
    }
}

pub fn allocator_name() -> &'static str {
    #[cfg(any(target_os = "macos", target_os = "windows"))]
    {
        "mimalloc（自动归还空闲页）"
    }
    #[cfg(all(target_os = "linux", target_env = "gnu"))]
    {
        "glibc（arena≤2，主动 malloc_trim）"
    }
    #[cfg(not(any(
        target_os = "macos",
        target_os = "windows",
        all(target_os = "linux", target_env = "gnu")
    )))]
    {
        "系统默认"
    }
}
