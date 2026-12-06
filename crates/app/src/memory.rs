//! 全局内存分配器配置与操作系统堆内存主动归还。
//!
//! - Windows：启用 `mimalloc` 全局分配器，降低多线程渲染堆碎片并自动向系统归还空闲页。
//! - macOS：沿用苹果原生 `libmalloc`（针对 16 KB 页与统一内存调优，实测显著低于 `mimalloc` 多线段开销），
//!   并在切文档、大图渲染、导出与空闲后调用 `malloc_zone_pressure_relief` 主动归还空闲区。
//! - Linux / UOS (glibc)：启动时限制 per-thread arena 数量，并在切文档、导出与空闲后调用 `malloc_trim(0)`。

#[cfg(target_os = "windows")]
#[global_allocator]
static GLOBAL: mimalloc::MiMalloc = mimalloc::MiMalloc;

#[cfg(target_os = "macos")]
extern "C" {
    fn malloc_zone_pressure_relief(zone: *mut libc::c_void, goal: libc::size_t) -> libc::size_t;
}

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
    #[cfg(target_os = "macos")]
    unsafe {
        // 通知系统所有 malloc zone 尽可能释放空闲页回内核。
        malloc_zone_pressure_relief(std::ptr::null_mut(), 0);
    }
}

pub fn allocator_name() -> &'static str {
    #[cfg(target_os = "windows")]
    {
        "mimalloc（自动归还空闲页）"
    }
    #[cfg(target_os = "macos")]
    {
        "系统 libmalloc（主动 pressure_relief）"
    }
    #[cfg(all(target_os = "linux", target_env = "gnu"))]
    {
        "glibc（arena≤2，主动 malloc_trim）"
    }
    #[cfg(not(any(
        target_os = "windows",
        target_os = "macos",
        all(target_os = "linux", target_env = "gnu")
    )))]
    {
        "系统默认"
    }
}
