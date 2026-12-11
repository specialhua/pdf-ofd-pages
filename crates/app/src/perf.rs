//! 轻量级用户体验性能埋点（默认关闭，通过 `PDF_OFD_PERF_LOG=1` 开启）。

use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::OnceLock;
use std::time::Instant;

static ENABLED: OnceLock<bool> = OnceLock::new();
static STARTED: OnceLock<Instant> = OnceLock::new();
static OPEN_STARTED: OnceLock<std::sync::Mutex<Option<(i32, Instant)>>> = OnceLock::new();
static FIRST_TILE_LOGGED: AtomicBool = AtomicBool::new(false);
static FIRST_SCREEN_LOGGED: AtomicBool = AtomicBool::new(false);

pub fn init(started: Instant) {
    let _ = STARTED.set(started);
}

pub fn enabled() -> bool {
    *ENABLED.get_or_init(|| {
        std::env::var_os("PDF_OFD_PERF_LOG")
            .is_some_and(|value| !value.is_empty() && value != "0")
    })
}

pub fn since_start_ms() -> u128 {
    STARTED
        .get()
        .map_or(0, |started| started.elapsed().as_millis())
}

pub fn log(event: &str, detail: &str) {
    if enabled() {
        eprintln!("[perf +{:>5}ms] {event}: {detail}", since_start_ms());
    }
}

pub fn mark_open_started(revision: i32, begin: Instant) {
    if !enabled() {
        return;
    }
    FIRST_TILE_LOGGED.store(false, Ordering::Relaxed);
    FIRST_SCREEN_LOGGED.store(false, Ordering::Relaxed);
    if let Ok(mut guard) = OPEN_STARTED.get_or_init(Default::default).lock() {
        *guard = Some((revision, begin));
    }
}

pub fn since_open_ms(revision: i32) -> Option<u128> {
    let guard = OPEN_STARTED.get_or_init(Default::default).lock().ok()?;
    let (rev, begin) = (*guard)?;
    (rev == revision).then(|| begin.elapsed().as_millis())
}

pub fn log_first_tile_if_needed(revision: i32, source_index: usize, edge: u32, tile_ms: i32) {
    if !enabled() {
        return;
    }
    if !FIRST_TILE_LOGGED.swap(true, Ordering::Relaxed) {
        let open_ms = since_open_ms(revision).unwrap_or(0);
        log(
            "first_tile_ready",
            &format!(
                "rev={revision} page={} edge={edge}px tile={tile_ms}ms from_open={open_ms}ms",
                source_index + 1
            ),
        );
    }
}

pub fn log_first_screen_if_needed(
    revision: i32,
    visible_count: usize,
    edge: u32,
    median_ms: Option<i32>,
) {
    if !enabled() || visible_count == 0 {
        return;
    }
    if !FIRST_SCREEN_LOGGED.swap(true, Ordering::Relaxed) {
        let open_ms = since_open_ms(revision).unwrap_or(0);
        let median = median_ms.map_or_else(|| "-".into(), |ms| format!("{ms}ms"));
        log(
            "first_screen_ready",
            &format!(
                "rev={revision} visible={visible_count} edge={edge}px median_tile={median} from_open={open_ms}ms"
            ),
        );
    }
}
