//! PDF 与 OFD 的缩略图在独立线程池并发渲染：
//! - 支持视口有效性校验（滑出当前视口+预取区的排队任务直接跳过，减少无效 CPU 与堆分配）；
//! - 每条工作线程按文档作用域复用有界 `hayro::RenderCache`（同文档复用已解析字体与共享资源，定期重置、空闲自动释放）；
//! - 切换文档时立刻清空旧文档排队任务，避免旧 `Arc<Pdf>` / `Arc<OfdDocument>` 滞留。

use crate::{document, memory, MainWindow};
use hayro::hayro_syntax::Pdf;
use hayro::RenderCache;
use slint::{Image, Rgb8Pixel, SharedPixelBuffer, Weak};
use std::collections::{HashSet, VecDeque};
use std::sync::{
    atomic::{AtomicI32, Ordering},
    Arc, Condvar, Mutex, OnceLock,
};
use std::time::{Duration, Instant};

const RENDER_CACHE_RESET_INTERVAL: usize = 16;
const IDLE_CACHE_TTL: Duration = Duration::from_secs(2);

pub fn worker_count() -> usize {
    static COUNT: OnceLock<usize> = OnceLock::new();
    *COUNT.get_or_init(|| {
        let cores = std::thread::available_parallelism().map_or(4, |n| n.get());
        if cfg!(feature = "desktop") {
            // 收敛至 2~4 线程：在内存带宽接近饱和前截断，并发渲染内存尖峰减半且不抢占 UI 线程。
            cores.saturating_sub(1).clamp(2, 4)
        } else {
            cores.saturating_sub(1).clamp(1, 2)
        }
    })
}

/// 记录当前主线程视口（含预取行）仍需渲染的源页集合，供工作线程快速丢弃过期任务。
#[derive(Default)]
pub struct ViewportTracker {
    state: Mutex<(i32, HashSet<usize>)>,
}

impl ViewportTracker {
    pub fn update(&self, revision: i32, wanted: HashSet<usize>) {
        if let Ok(mut guard) = self.state.lock() {
            *guard = (revision, wanted);
        }
    }

    pub fn is_wanted(&self, revision: i32, source_index: usize) -> bool {
        self.state.lock().map_or(true, |guard| {
            // 若尚未同步该版本视口集合则放行，避免初始化竞态误丢首批任务。
            guard.0 != revision || guard.1.contains(&source_index)
        })
    }
}

pub enum Source {
    Pdf(Arc<Pdf>),
    Ofd(Arc<ofdrw::OfdRenderSession>),
}

pub struct Task {
    pub revision: i32,
    pub index: usize,
    pub source: Source,
    pub dpi: f32,
}

#[derive(Default)]
struct Queue {
    tasks: VecDeque<Task>,
    closed: bool,
}

#[derive(Clone)]
pub struct Pool {
    shared: Arc<(Mutex<Queue>, Condvar)>,
}

impl Pool {
    pub fn send(&self, task: Task) -> Result<(), ()> {
        let mut queue = self.shared.0.lock().unwrap();
        if queue.closed {
            return Err(());
        }
        queue.tasks.push_back(task);
        self.shared.1.notify_one();
        Ok(())
    }

    /// 切换文档时立刻清理旧版本的排队任务，释放旧文档的 `Arc` 引用。
    pub fn discard_stale(&self, active_revision: i32) {
        let mut queue = self.shared.0.lock().unwrap();
        queue.tasks.retain(|task| task.revision == active_revision);
    }
}

enum PopResult {
    Task(Task),
    TimedOut,
    Closed,
}

fn pop_task(shared: &(Mutex<Queue>, Condvar), timeout: Option<Duration>) -> PopResult {
    let mut queue = shared.0.lock().unwrap();
    loop {
        if let Some(task) = queue.tasks.pop_front() {
            return PopResult::Task(task);
        }
        if queue.closed {
            return PopResult::Closed;
        }
        match timeout {
            Some(ttl) => {
                let (next, result) = shared.1.wait_timeout(queue, ttl).unwrap();
                queue = next;
                if result.timed_out() && queue.tasks.is_empty() {
                    return PopResult::TimedOut;
                }
            }
            None => {
                queue = shared.1.wait(queue).unwrap();
            }
        }
    }
}

/// 在单份 `Arc<Pdf>` 的栈作用域内复用 `RenderCache`，无需 `unsafe`；
/// 切换文档、达到重置上限或线程空闲超时后自动退出作用域释放缓存。
fn run_pdf_batch(
    first: Task,
    pdf: Arc<Pdf>,
    shared: &(Mutex<Queue>, Condvar),
    window: &Weak<MainWindow>,
    active_revision: &AtomicI32,
    viewport: &ViewportTracker,
) -> Option<Task> {
    let batch_revision = first.revision;
    let mut cache = RenderCache::new();
    let mut uses = 0usize;
    let mut current = first;

    loop {
        let started = Instant::now();
        let still_current = active_revision.load(Ordering::Relaxed) == current.revision;
        let still_wanted = still_current && viewport.is_wanted(current.revision, current.index);
        let buffer = if still_wanted {
            if uses >= RENDER_CACHE_RESET_INTERVAL {
                cache = RenderCache::new();
                uses = 0;
            }
            uses += 1;
            document::render_pdf_rgb8(&pdf, current.index, current.dpi, &cache).ok()
        } else {
            None
        };
        complete(
            window,
            current.revision,
            current.index,
            buffer,
            started,
            !still_wanted,
        );

        match pop_task(shared, Some(IDLE_CACHE_TTL)) {
            PopResult::Task(next) => {
                if next.revision == batch_revision
                    && matches!(&next.source, Source::Pdf(other) if Arc::ptr_eq(&pdf, other))
                {
                    current = next;
                    continue;
                }
                return Some(next);
            }
            PopResult::TimedOut => {
                // 退出作用域释放 RenderCache 与本地 pdf 克隆，并主动归还堆空闲页。
                drop(cache);
                drop(pdf);
                memory::trim();
                return None;
            }
            PopResult::Closed => return None,
        }
    }
}

pub fn start(
    window: &Weak<MainWindow>,
    active_revision: &Arc<AtomicI32>,
    viewport: &Arc<ViewportTracker>,
) -> Pool {
    let shared = Arc::new((Mutex::new(Queue::default()), Condvar::new()));
    for _ in 0..worker_count() {
        let shared = Arc::clone(&shared);
        let window = window.clone();
        let active_revision = Arc::clone(active_revision);
        let viewport = Arc::clone(viewport);
        std::thread::spawn(move || {
            let mut pending: Option<Task> = None;
            loop {
                let task = match pending.take() {
                    Some(task) => task,
                    None => match pop_task(&shared, None) {
                        PopResult::Task(task) => task,
                        PopResult::TimedOut | PopResult::Closed => break,
                    },
                };
                match &task.source {
                    Source::Pdf(pdf) => {
                        let pdf = Arc::clone(pdf);
                        pending = run_pdf_batch(
                            task,
                            pdf,
                            &shared,
                            &window,
                            &active_revision,
                            &viewport,
                        );
                    }
                    Source::Ofd(doc) => {
                        let started = Instant::now();
                        let still_current =
                            active_revision.load(Ordering::Relaxed) == task.revision;
                        let still_wanted =
                            still_current && viewport.is_wanted(task.revision, task.index);
                        let buffer = if still_wanted {
                            document::render_ofd_rgb8(doc, task.index, task.dpi).ok()
                        } else {
                            None
                        };
                        complete(
                            &window,
                            task.revision,
                            task.index,
                            buffer,
                            started,
                            !still_wanted,
                        );
                    }
                }
            }
        });
    }
    Pool { shared }
}

pub fn complete(
    window: &Weak<MainWindow>,
    revision: i32,
    index: usize,
    buffer: Option<SharedPixelBuffer<Rgb8Pixel>>,
    started: Instant,
    cancelled: bool,
) {
    let elapsed = started.elapsed().as_millis().min(i32::MAX as u128) as i32;
    let _ = window.upgrade_in_event_loop(move |window| {
        let loaded = buffer.is_some();
        window.invoke_thumbnail_ready(
            revision,
            index as i32,
            buffer.map(Image::from_rgb8).unwrap_or_default(),
            loaded,
            if cancelled { -1 } else { elapsed },
        );
    });
}

#[cfg(test)]
mod tests {
    use super::ViewportTracker;
    use std::collections::HashSet;

    #[test]
    fn viewport_tracker_filters_scrolled_out_pages_for_active_revision() {
        let tracker = ViewportTracker::default();
        // 未同步该版本时默认放行，避免初始化竞态误丢任务。
        assert!(tracker.is_wanted(1, 0));

        let visible: HashSet<usize> = [10, 11, 12].into_iter().collect();
        tracker.update(1, visible);
        assert!(tracker.is_wanted(1, 10));
        assert!(!tracker.is_wanted(1, 0));
        // 新版本尚未 update 前默认放行。
        assert!(tracker.is_wanted(2, 0));
    }
}
