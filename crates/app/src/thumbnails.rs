//! PDF 与 OFD 的缩略图在独立线程池并发渲染：
//! - 支持视口有效性校验（滑出当前视口+预取区的排队任务直接跳过，减少无效 CPU 与堆分配）；
//! - 每条工作线程按文档作用域复用有界 `hayro::RenderCache`（同文档复用已解析字体与共享资源，定期重置、空闲自动释放）；
//! - 切换文档时立刻清空旧文档排队任务，避免旧 `Arc<Pdf>` / `Arc<OfdDocument>` 滞留。

use crate::{document, memory, MainWindow};
use hayro::hayro_syntax::Pdf;
use hayro::RenderCache;
use slint::{Image, Rgb8Pixel, SharedPixelBuffer, Weak};
use std::collections::{HashMap, HashSet, VecDeque};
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
        if let Ok(raw) = std::env::var("PDF_OFD_WORKERS") {
            if let Ok(n) = raw.trim().parse::<usize>() {
                return n.clamp(1, 8);
            }
        }
        let cores = std::thread::available_parallelism().map_or(4, |n| n.get());
        if cfg!(feature = "desktop") || cores >= 6 {
            // 桌面版与多核（≥6 核，如 8 核麒麟 990 / 飞腾）UOS 均收敛至 2~4 线程；低核设备保持 1~2 线程。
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

/// 单张缩略图在后台线程采集的全链路时间戳与拆分耗时。
#[derive(Clone, Debug)]
pub struct TileTiming {
    pub revision: i32,
    pub source_index: usize,
    pub dpi: f32,
    pub pixel_width: u32,
    pub pixel_height: u32,
    pub enqueued_at: Instant,
    pub worker_start_at: Instant,
    pub worker_done_at: Instant,
    pub engine_dur: Duration,
    pub rgb8_dur: Duration,
    pub ofd_timings: Option<ofdrw::RenderTimings>,
}

/// 缩略图工作线程、预览线程与主线程之间共享的轻量遥测与直连派发状态。
#[derive(Default)]
pub struct ThumbTelemetry {
    timings: Mutex<HashMap<(i32, usize), TileTiming>>,
    active_doc: Mutex<Option<(i32, Source, Pool)>>,
}

impl ThumbTelemetry {
    pub fn set_active_document(&self, revision: i32, source: Source, pool: Pool) {
        if let Ok(mut guard) = self.active_doc.lock() {
            *guard = Some((revision, source, pool));
        }
    }

    /// 主线程直接向缩略图线程池投递任务，绕开单线程文档主循环（悬停预览/导出不再阻塞缩略图入队）。
    /// 返回 `None` 表示未绑定直连文档（例如单元测试环境），调用方可回退到 `Job::Thumbnail`。
    pub fn try_dispatch_direct(
        &self,
        revision: i32,
        index: usize,
        edge: u32,
        enqueued_at: Instant,
    ) -> Option<Result<(), ()>> {
        let (source, pool) = {
            let guard = self.active_doc.lock().ok()?;
            let (rev, source, pool) = guard.as_ref()?;
            if *rev != revision {
                return None;
            }
            (source.clone_handle(), pool.clone())
        };
        let dpi = source.thumbnail_dpi(index, edge).ok()?;
        Some(pool.send(Task {
            revision,
            index,
            source,
            dpi,
            enqueued_at,
        }))
    }

    pub fn ofd_session_stats(&self, revision: i32) -> Option<ofdrw::RenderSessionStats> {
        let guard = self.active_doc.lock().ok()?;
        let (rev, source, _) = guard.as_ref()?;
        if *rev != revision {
            return None;
        }
        match source {
            Source::Ofd(session) => Some(session.stats()),
            Source::Pdf(_) => None,
        }
    }

    pub fn record_tile_timing(&self, timing: TileTiming) {
        if let Ok(mut guard) = self.timings.lock() {
            guard.insert((timing.revision, timing.source_index), timing);
        }
    }

    pub fn take_tile_timing(&self, revision: i32, source_index: usize) -> Option<TileTiming> {
        self.timings
            .lock()
            .ok()?
            .remove(&(revision, source_index))
    }

    pub fn discard_stale(&self, active_revision: i32) {
        if let Ok(mut guard) = self.timings.lock() {
            guard.retain(|&(rev, _), _| rev == active_revision);
        }
    }
}

pub enum Source {
    Pdf(Arc<Pdf>),
    Ofd(Arc<ofdrw::OfdRenderSession>),
}

impl Source {
    fn clone_handle(&self) -> Self {
        match self {
            Self::Pdf(pdf) => Self::Pdf(Arc::clone(pdf)),
            Self::Ofd(session) => Self::Ofd(Arc::clone(session)),
        }
    }

    fn thumbnail_dpi(&self, index: usize, edge: u32) -> Result<f32, String> {
        let doc = match self {
            Self::Pdf(pdf) => document::Document::Pdf(Arc::clone(pdf)),
            Self::Ofd(session) => document::Document::Ofd(Arc::clone(session)),
        };
        doc.thumbnail_dpi(index, edge)
    }
}

pub struct Task {
    pub revision: i32,
    pub index: usize,
    pub source: Source,
    pub dpi: f32,
    pub enqueued_at: Instant,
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
    telemetry: &ThumbTelemetry,
) -> Option<Task> {
    let batch_revision = first.revision;
    let mut cache = RenderCache::new();
    let mut uses = 0usize;
    let mut current = first;

    loop {
        let started = Instant::now();
        let still_current = active_revision.load(Ordering::Relaxed) == current.revision;
        let still_wanted = still_current && viewport.is_wanted(current.revision, current.index);
        let rendered = if still_wanted {
            if uses >= RENDER_CACHE_RESET_INTERVAL {
                cache = RenderCache::new();
                uses = 0;
            }
            uses += 1;
            document::render_pdf_rgb8_timed(&pdf, current.index, current.dpi, &cache).ok()
        } else {
            None
        };
        let done_at = Instant::now();
        let (buffer, engine_dur, rgb8_dur, pixel_width, pixel_height) = match rendered {
            Some(r) => {
                let w = r.buffer.width();
                let h = r.buffer.height();
                (Some(r.buffer), r.engine_dur, r.rgb8_dur, w, h)
            }
            None => (None, Duration::ZERO, Duration::ZERO, 0, 0),
        };
        telemetry.record_tile_timing(TileTiming {
            revision: current.revision,
            source_index: current.index,
            dpi: current.dpi,
            pixel_width,
            pixel_height,
            enqueued_at: current.enqueued_at,
            worker_start_at: started,
            worker_done_at: done_at,
            engine_dur,
            rgb8_dur,
            ofd_timings: None,
        });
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
    telemetry: &Arc<ThumbTelemetry>,
) -> Pool {
    let shared = Arc::new((Mutex::new(Queue::default()), Condvar::new()));
    for _ in 0..worker_count() {
        let shared = Arc::clone(&shared);
        let window = window.clone();
        let active_revision = Arc::clone(active_revision);
        let viewport = Arc::clone(viewport);
        let telemetry = Arc::clone(telemetry);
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
                            &telemetry,
                        );
                    }
                    Source::Ofd(doc) => {
                        let started = Instant::now();
                        let still_current =
                            active_revision.load(Ordering::Relaxed) == task.revision;
                        let still_wanted =
                            still_current && viewport.is_wanted(task.revision, task.index);
                        let rendered = if still_wanted {
                            document::render_ofd_rgb8_profiled(doc, task.index, task.dpi).ok()
                        } else {
                            None
                        };
                        let done_at = Instant::now();
                        let (buffer, engine_dur, rgb8_dur, pixel_width, pixel_height, ofd_timings) =
                            match rendered {
                                Some((r, timings)) => {
                                    let w = r.buffer.width();
                                    let h = r.buffer.height();
                                    (Some(r.buffer), r.engine_dur, r.rgb8_dur, w, h, Some(timings))
                                }
                                None => (None, Duration::ZERO, Duration::ZERO, 0, 0, None),
                            };
                        telemetry.record_tile_timing(TileTiming {
                            revision: task.revision,
                            source_index: task.index,
                            dpi: task.dpi,
                            pixel_width,
                            pixel_height,
                            enqueued_at: task.enqueued_at,
                            worker_start_at: started,
                            worker_done_at: done_at,
                            engine_dur,
                            rgb8_dur,
                            ofd_timings,
                        });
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
