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

#[cfg(all(target_os = "linux", target_env = "gnu"))]
fn configured_arena_max() -> libc::c_int {
    static ARENAS: std::sync::OnceLock<libc::c_int> = std::sync::OnceLock::new();
    *ARENAS.get_or_init(|| {
        if let Ok(raw) = std::env::var("PDF_OFD_ARENA_MAX") {
            if let Ok(n) = raw.trim().parse::<libc::c_int>() {
                return n.clamp(1, 16);
            }
        }
        // 与缩略图工作线程数匹配（至少 4 个），避免多线程 SVG/字体分配在 2 个 glibc arena 上互斥排队。
        crate::thumbnails::worker_count().clamp(4, 8) as libc::c_int
    })
}

pub fn init() {
    #[cfg(all(target_os = "linux", target_env = "gnu"))]
    unsafe {
        libc::mallopt(libc::M_ARENA_MAX, configured_arena_max());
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

pub fn allocator_name() -> String {
    #[cfg(target_os = "windows")]
    {
        "mimalloc（自动归还空闲页）".into()
    }
    #[cfg(target_os = "macos")]
    {
        "系统 libmalloc（主动 pressure_relief）".into()
    }
    #[cfg(all(target_os = "linux", target_env = "gnu"))]
    {
        format!("glibc（arena≤{}，主动 malloc_trim）", configured_arena_max())
    }
    #[cfg(not(any(
        target_os = "windows",
        target_os = "macos",
        all(target_os = "linux", target_env = "gnu")
    )))]
    {
        "系统默认".into()
    }
}
