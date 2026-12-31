//! 缩略图优先请求可见页，按文档版本丢弃旧的结果，并管理选页、旋转、拖拽排序与撤销。
//!
//! 缓存采用 L1 / L2 双层真 LRU：
//! - L1（热区）：保存已解码的 `slint::Image`，按 CPU + GPU 综合占用记账；
//! - L2（温区）：L1 淘汰时用 QOI 无损压缩成 RGB8 字节（零 GPU 纹理），翻回时毫秒级恢复，无需重渲。

use crate::{
    document::{PreviewMode, PreviewSize},
    grid::{Grid, Insertion},
    pages::{format_ranges, ExportPage, ExportScope, PageList, Rotation},
    report::DiagnosticLog,
    screen_preview::{PreviewAction, Screen, ScreenPreviewHost},
    thumb_codec::CompressedRgb,
    thumbnails::{self, ThumbTelemetry, ViewportTracker},
};
use crate::{DetailWindow, InsertionGuide, Job, Landing, MainWindow, RemovedPage, Thumbnail, ThumbnailBounds, TileMotion};
use slint::winit_030::{
    winit::{
        event::{ElementState, MouseButton, MouseScrollDelta, WindowEvent},
        keyboard::{Key, ModifiersState, NamedKey},
    },
    EventResult, WinitWindowAccessor,
};
use slint::{
    ComponentHandle, Image, Model, Rgb8Pixel, SharedPixelBuffer, Timer, TimerMode, VecModel, Weak,
};
use std::cell::{Cell, RefCell};
use std::collections::{BTreeMap, HashMap, HashSet, VecDeque};
use std::path::PathBuf;
use std::rc::Rc;
use std::sync::mpsc::Sender;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

#[cfg(feature = "desktop")]
const L1_CACHE_PAGES: usize = 32;
#[cfg(not(feature = "desktop"))]
const L1_CACHE_PAGES: usize = 24;
/// L1 热区总预算（`desktop` 按 CPU RGB8 + GPU RGBA8 ≈ 7 B/px 估算；`compat` 纯软渲按 3 B/px 估算）。
#[cfg(feature = "desktop")]
const L1_CACHE_BYTES: usize = 48 * 1024 * 1024;
#[cfg(not(feature = "desktop"))]
const L1_CACHE_BYTES: usize = 24 * 1024 * 1024;
#[cfg(feature = "desktop")]
const L2_CACHE_PAGES: usize = 240;
#[cfg(not(feature = "desktop"))]
const L2_CACHE_PAGES: usize = 128;
#[cfg(feature = "desktop")]
const L2_CACHE_BYTES: usize = 16 * 1024 * 1024;
#[cfg(not(feature = "desktop"))]
const L2_CACHE_BYTES: usize = 10 * 1024 * 1024;
const SCROLL_IDLE: Duration = Duration::from_millis(70);
const HOVER_DELAY: Duration = Duration::from_millis(500);

pub fn schedule_summary() -> String {
    let prefetch = if cfg!(feature = "desktop") {
        "上下各1行"
    } else {
        "向下1行"
    };
    let edge_caps = if cfg!(feature = "desktop") {
        "576/768/896px"
    } else {
        "448/576/640px"
    };
    format!(
        "线程 {}，OFD及单列滚动防抖 {} ms，多列预取 {}，多列长边上限 {}，L1 {}页/{}MB，L2 {}页/{}MB",
        thumbnails::worker_count(),
        SCROLL_IDLE.as_millis(),
        prefetch,
        edge_caps,
        L1_CACHE_PAGES,
        L1_CACHE_BYTES / (1024 * 1024),
        L2_CACHE_PAGES,
        L2_CACHE_BYTES / (1024 * 1024),
    )
}

struct HotThumbnail {
    source_index: usize,
    edge: u32,
    image: Option<Image>,
    rotated: Option<(Rotation, Image)>,
}

impl HotThumbnail {
    fn bytes(&self) -> usize {
        let base = self.image.as_ref().map_or(0, image_footprint_bytes);
        let rot = self
            .rotated
            .as_ref()
            .map_or(0, |(_, img)| image_footprint_bytes(img));
        base + rot
    }

    fn image_for(&mut self, rotation: Rotation) -> Option<Image> {
        let base = self.image.as_ref()?;
        if rotation == Rotation::Deg0 {
            return Some(base.clone());
        }
        if let Some((cached_rot, img)) = &self.rotated {
            if *cached_rot == rotation {
                return Some(img.clone());
            }
        }
        let rotated = rotate_slint_image(base, rotation);
        self.rotated = Some((rotation, rotated.clone()));
        Some(rotated)
    }
}

struct WarmThumbnail {
    source_index: usize,
    edge: u32,
    compressed: CompressedRgb,
}

#[derive(Default)]
struct ThumbnailCache {
    hot: VecDeque<HotThumbnail>,
    hot_bytes: usize,
    warm: VecDeque<WarmThumbnail>,
    warm_bytes: usize,
}

impl ThumbnailCache {
    fn clear(&mut self) {
        self.hot.clear();
        self.hot_bytes = 0;
        self.warm.clear();
        self.warm_bytes = 0;
    }

    #[cfg(test)]
    fn is_empty(&self) -> bool {
        self.hot.is_empty() && self.warm.is_empty()
    }

    fn cached_edge(&self, source_index: usize) -> Option<u32> {
        self.hot
            .iter()
            .find(|entry| entry.source_index == source_index)
            .map(|entry| entry.edge)
            .or_else(|| {
                self.warm
                    .iter()
                    .find(|entry| entry.source_index == source_index)
                    .map(|entry| entry.edge)
            })
    }

    fn insert(&mut self, source_index: usize, edge: u32, image: Image, loaded: bool) {
        let old_hot = self
            .hot
            .iter()
            .position(|entry| entry.source_index == source_index)
            .map(|pos| {
                let removed = self.hot.remove(pos).unwrap();
                self.hot_bytes = self.hot_bytes.saturating_sub(removed.bytes());
                removed
            });
        let old_warm = self
            .warm
            .iter()
            .position(|entry| entry.source_index == source_index)
            .map(|pos| {
                let removed = self.warm.remove(pos).unwrap();
                self.warm_bytes = self
                    .warm_bytes
                    .saturating_sub(removed.compressed.byte_len());
                removed
            });

        let resolved_image = if loaded {
            Some(image)
        } else {
            old_hot.and_then(|entry| entry.image).or_else(|| {
                old_warm
                    .and_then(|entry| entry.compressed.decode())
                    .map(Image::from_rgb8)
            })
        };
        let entry = HotThumbnail {
            source_index,
            edge,
            image: resolved_image,
            rotated: None,
        };
        self.hot_bytes += entry.bytes();
        self.hot.push_back(entry);
    }

    /// 命中时刷新 LRU 顺序；若命中 L2 温缓存则即时解码回升至 L1。
    fn get_for_display(
        &mut self,
        source_index: usize,
        rotation: Rotation,
    ) -> Option<(u32, Option<Image>)> {
        self.get_for_display_timed(source_index, rotation)
            .map(|(edge, image, _)| (edge, image))
    }

    fn get_for_display_timed(
        &mut self,
        source_index: usize,
        rotation: Rotation,
    ) -> Option<(u32, Option<Image>, Option<Duration>)> {
        if let Some(pos) = self
            .hot
            .iter()
            .position(|entry| entry.source_index == source_index)
        {
            let mut entry = self.hot.remove(pos).unwrap();
            let before = entry.bytes();
            let edge = entry.edge;
            let image = entry.image_for(rotation);
            let after = entry.bytes();
            self.hot_bytes = self.hot_bytes.saturating_sub(before) + after;
            self.hot.push_back(entry);
            return Some((edge, image, None));
        }

        if let Some(pos) = self
            .warm
            .iter()
            .position(|entry| entry.source_index == source_index)
        {
            let t0 = Instant::now();
            let warm = self.warm.remove(pos).unwrap();
            self.warm_bytes = self.warm_bytes.saturating_sub(warm.compressed.byte_len());
            let decoded = warm.compressed.decode().map(Image::from_rgb8);
            let mut hot = HotThumbnail {
                source_index: warm.source_index,
                edge: warm.edge,
                image: decoded,
                rotated: None,
            };
            let image = hot.image_for(rotation);
            let edge = hot.edge;
            self.hot_bytes += hot.bytes();
            self.hot.push_back(hot);
            return Some((edge, image, Some(t0.elapsed())));
        }
        None
    }

    fn evict(&mut self, visible_sources: &HashSet<usize>, min_hot_pages: usize) -> (usize, Duration) {
        self.evict_with_limits(
            visible_sources,
            L1_CACHE_PAGES.max(min_hot_pages),
            L1_CACHE_BYTES,
            L2_CACHE_PAGES,
            L2_CACHE_BYTES,
        )
    }

    fn evict_with_limits(
        &mut self,
        visible_sources: &HashSet<usize>,
        max_hot_pages: usize,
        max_hot_bytes: usize,
        max_warm_pages: usize,
        max_warm_bytes: usize,
    ) -> (usize, Duration) {
        let mut demoted = 0usize;
        let mut demote_dur = Duration::ZERO;
        while self.hot.len() > max_hot_pages || self.hot_bytes > max_hot_bytes {
            let Some(slot) = self
                .hot
                .iter()
                .position(|cached| !visible_sources.contains(&cached.source_index))
            else {
                break;
            };
            let evicted = self.hot.remove(slot).unwrap();
            self.hot_bytes = self.hot_bytes.saturating_sub(evicted.bytes());
            let t0 = Instant::now();
            if self.demote_to_warm(evicted, max_warm_pages, max_warm_bytes) {
                demoted += 1;
                demote_dur += t0.elapsed();
            }
        }
        (demoted, demote_dur)
    }

    fn demote_to_warm(
        &mut self,
        entry: HotThumbnail,
        max_warm_pages: usize,
        max_warm_bytes: usize,
    ) -> bool {
        if max_warm_pages == 0 || max_warm_bytes == 0 {
            return false;
        }
        let Some(image) = entry.image else {
            return false;
        };
        let size = image.size();
        if size.width == 0 || size.height == 0 {
            return false;
        }
        let Some(rgb) = image.to_rgb8() else {
            return false;
        };
        let compressed = CompressedRgb::encode(&rgb);
        let len = compressed.byte_len();
        if len > max_warm_bytes {
            return false;
        }
        if let Some(pos) = self
            .warm
            .iter()
            .position(|old| old.source_index == entry.source_index)
        {
            let removed = self.warm.remove(pos).unwrap();
            self.warm_bytes = self
                .warm_bytes
                .saturating_sub(removed.compressed.byte_len());
        }
        while self.warm.len() >= max_warm_pages || self.warm_bytes + len > max_warm_bytes {
            let Some(oldest) = self.warm.pop_front() else {
                break;
            };
            self.warm_bytes = self
                .warm_bytes
                .saturating_sub(oldest.compressed.byte_len());
        }
        self.warm_bytes += len;
        self.warm.push_back(WarmThumbnail {
            source_index: entry.source_index,
            edge: entry.edge,
            compressed,
        });
        true
    }
}

fn image_footprint_bytes(image: &Image) -> usize {
    let size = image.size();
    let pixels = size.width as usize * size.height as usize;
    if cfg!(feature = "desktop") {
        // CPU RGB8 (3B) + FemtoVG OpenGL RGBA8 纹理副本 (4B) ≈ 7 B/px
        pixels * 7
    } else {
        // compat 纯软件渲染仅占 CPU RGB8 (3B)
        pixels * 3
    }
}

fn rotate_slint_image(image: &Image, rotation: Rotation) -> Image {
    if rotation == Rotation::Deg0 {
        return image.clone();
    }
    let Some(src) = image.to_rgb8() else {
        return image.clone();
    };
    let w = src.width() as usize;
    let h = src.height() as usize;
    if w == 0 || h == 0 {
        return image.clone();
    }
    let pixels = src.as_slice();
    let rotated = match rotation {
        Rotation::Deg0 => src,
        Rotation::Deg90 => {
            let mut out = SharedPixelBuffer::<Rgb8Pixel>::new(h as u32, w as u32);
            let dst = out.make_mut_slice();
            for y in 0..h {
                let row = y * w;
                let nx = h - 1 - y;
                for x in 0..w {
                    dst[x * h + nx] = pixels[row + x];
                }
            }
            out
        }
        Rotation::Deg180 => {
            let mut out = SharedPixelBuffer::<Rgb8Pixel>::new(w as u32, h as u32);
            let dst = out.make_mut_slice();
            let total = w * h;
            for (i, &px) in pixels.iter().enumerate() {
                dst[total - 1 - i] = px;
            }
            out
        }
        Rotation::Deg270 => {
            let mut out = SharedPixelBuffer::<Rgb8Pixel>::new(h as u32, w as u32);
            let dst = out.make_mut_slice();
            for y in 0..h {
                let row = y * w;
                for x in 0..w {
                    dst[(w - 1 - x) * h + y] = pixels[row + x];
                }
            }
            out
        }
    };
    Image::from_rgb8(rotated)
}

#[derive(Clone, Copy)]
struct ThumbnailRequest {
    edge: u32,
    enqueued_at: Instant,
}

#[derive(Clone, Copy)]
struct ThumbSample {
    render_ms: i32,
    visible_ms: Option<u32>,
    edge: u32,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum BatchKind {
    FirstScreen,
    Scroll,
    Viewport,
}

impl BatchKind {
    fn label(self) -> &'static str {
        match self {
            Self::FirstScreen => "首屏",
            Self::Scroll => "滚动",
            Self::Viewport => "视口",
        }
    }
}

struct TileRecord {
    source_index: usize,
    requested_edge: u32,
    dpi: f32,
    pixel_width: u32,
    pixel_height: u32,
    visible_ms: Option<u32>,
    wait_dispatch_ms: Option<u32>,
    queue_ms: u32,
    engine_dur: Duration,
    rgb8_dur: Duration,
    ui_post_ms: u32,
    ui_apply_ms: u32,
    loaded: bool,
    ofd_timings: Option<ofdrw::RenderTimings>,
}

impl TileRecord {
    fn render_dur(&self) -> Duration {
        self.engine_dur + self.rgb8_dur
    }

    fn render_ms(&self) -> u32 {
        dur_ms_u32(self.render_dur())
    }
}

struct ThumbBatch {
    id: u64,
    kind: BatchKind,
    started_at: Instant,
    scroll_debounce_ms: u32,
    first_tile_ms: Option<u32>,
    tracked_sources: HashSet<usize>,
    records: Vec<TileRecord>,
    qoi_demoted: usize,
    qoi_demote_dur: Duration,
    l2_promoted: usize,
    l2_decode_dur: Duration,
}

impl ThumbBatch {
    fn new(id: u64, kind: BatchKind, started_at: Instant, scroll_debounce_ms: u32) -> Self {
        Self {
            id,
            kind,
            started_at,
            scroll_debounce_ms,
            first_tile_ms: None,
            tracked_sources: HashSet::new(),
            records: Vec::new(),
            qoi_demoted: 0,
            qoi_demote_dur: Duration::ZERO,
            l2_promoted: 0,
            l2_decode_dur: Duration::ZERO,
        }
    }
}

struct RefreshOutcome {
    all_visible_ready: bool,
    visible_count: usize,
    columns: usize,
    window_width: u32,
    window_height: u32,
    scale: f32,
    pending_count: usize,
}

fn dur_ms_u32(d: Duration) -> u32 {
    d.as_millis().min(u32::MAX as u128) as u32
}

fn dur_ms_f64(d: Duration) -> f64 {
    d.as_secs_f64() * 1000.0
}

fn median_u32(values: &mut [u32]) -> Option<u32> {
    if values.is_empty() {
        return None;
    }
    values.sort_unstable();
    Some(values[values.len() / 2])
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum HoverTarget {
    Grid(usize),
    Removed(usize),
}

#[derive(Clone, Copy)]
struct Anchor {
    target: HoverTarget,
    source_index: usize,
    rotation: Rotation,
    x: f32,
    y: f32,
    paper: [f32; 4],
}

#[derive(Clone, Copy, Debug)]
struct DragState {
    from: usize,
    target: Option<Insertion>,
    x: f32,
    y: f32,
}

#[derive(Default)]
struct State {
    revision: i32,
    pages: PageList,
    cache: ThumbnailCache,
    pending: BTreeMap<(i32, usize), ThumbnailRequest>,
    preview_pending: Option<i32>,
    source_ratios: Vec<f32>,
    grid: Option<Grid>,
    is_ofd: bool,
    thumbnail_samples: VecDeque<ThumbSample>,
    visible_since: HashMap<usize, Instant>,
    last_scroll_at: Option<Instant>,
    next_batch_id: u64,
    active_batch: Option<ThumbBatch>,
    drag: Option<DragState>,
    /// 「只看导出页」：网格只显示将要导出的页。
    export_only: bool,
    /// 网格位置 -> `pages.entries` 下标。未筛选时为恒等映射。
    view: Vec<usize>,
    reordered: Vec<bool>,
    show_all_sources: bool,
    /// 含电子签章外观的源页索引（0-based）。
    stamped_sources: HashSet<usize>,
}

impl State {
    /// 按当前页序与选择重建网格映射；映射变化时作废布局。
    fn sync_view(&mut self) {
        self.show_all_sources =
            self.export_only && self.pages.export_scope() == ExportScope::Selected;
        let view = if self.export_only {
            let slots = self.pages.export_slots();
            if slots.is_empty() {
                self.export_only = false;
                (0..self.pages.entries.len()).collect()
            } else {
                slots
            }
        } else {
            (0..self.pages.entries.len()).collect()
        };
        if view != self.view {
            self.view = view;
            self.grid = None;
            self.drag = None;
        }
    }

    fn entry_slot(&self, position: usize) -> Option<usize> {
        self.view
            .get(position)
            .copied()
            .filter(|&slot| slot < self.pages.entries.len())
    }

    fn ratio_for_source(&self, source_index: usize, rotation: Rotation) -> f32 {
        let raw = self
            .source_ratios
            .get(source_index)
            .copied()
            .unwrap_or(std::f32::consts::SQRT_2);
        if rotation.swaps_axes() && raw > 0.0 {
            1.0 / raw
        } else {
            raw
        }
    }

    fn ratio_for_slot(&self, slot: usize) -> f32 {
        let Some(page) = self.pages.entries.get(slot) else {
            return std::f32::consts::SQRT_2;
        };
        self.ratio_for_source(page.source_index, page.rotation)
    }

    fn effective_ratios(&self) -> Vec<f32> {
        self.view
            .iter()
            .map(|&slot| self.ratio_for_slot(slot))
            .collect()
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum PendingAction {
    Close,
    OpenPicker,
    OpenPath(PathBuf),
}

type OpenPickerHandler = Box<dyn Fn(&MainWindow)>;

pub struct Browser {
    window: Weak<MainWindow>,
    worker: Sender<Job>,
    viewport: Arc<ViewportTracker>,
    telemetry: Arc<ThumbTelemetry>,
    diagnostics: Arc<Mutex<DiagnosticLog>>,
    state: RefCell<State>,
    tiles: Rc<VecModel<Thumbnail>>,
    removed: Rc<VecModel<RemovedPage>>,
    main_cursor: Cell<Option<(f32, f32)>>,
    pointer_target: Cell<Option<Anchor>>,
    space_consumed: Cell<bool>,
    middle_consumed: Cell<bool>,
    detail_cursor: Cell<Option<(f32, f32)>>,
    suppress_at: Cell<Option<(f32, f32)>>,
    detail: Cell<Option<Anchor>>,
    detail_window: RefCell<Option<DetailWindow>>,
    detail_timer: Timer,
    requested_edge: Cell<u32>,
    hovered: Cell<Option<Anchor>>,
    blocked_hover: Cell<Option<(HoverTarget, bool)>>,
    preview_id: Cell<i32>,
    screen_preview: ScreenPreviewHost,
    preview_screen: RefCell<Option<Screen>>,
    preview_needed: Cell<Option<(usize, PreviewSize, Rotation)>>,
    modifiers: Cell<ModifiersState>,
    dismiss_timer: Timer,
    hover_timer: Timer,
    scroll_timer: Timer,
    edge_timer: Timer,
    landing_timer: Timer,
    landing_scroll: Cell<f32>,
    scroll_samples: RefCell<crate::perf::ScrollSamples>,
    scroll_report_timer: Timer,
    pending_action: RefCell<Option<PendingAction>>,
    exporting_for_pending: Cell<bool>,
    force_close: Cell<bool>,
    open_picker: RefCell<Option<OpenPickerHandler>>,
}

impl Browser {
    #[cfg(test)]
    pub fn connect(window: &MainWindow, worker: Sender<Job>) -> Rc<Self> {
        Self::connect_with_viewport(
            window,
            worker,
            Arc::default(),
            Arc::default(),
            Arc::default(),
        )
    }

    pub fn connect_with_viewport(
        window: &MainWindow,
        worker: Sender<Job>,
        viewport: Arc<ViewportTracker>,
        telemetry: Arc<ThumbTelemetry>,
        diagnostics: Arc<Mutex<DiagnosticLog>>,
    ) -> Rc<Self> {
        let tiles = Rc::new(VecModel::default());
        window.set_thumbnails(tiles.clone().into());
        let removed = Rc::new(VecModel::default());
        window.set_removed_pages(removed.clone().into());
        let browser = Rc::new(Self {
            window: window.as_weak(),
            worker,
            viewport,
            telemetry,
            diagnostics,
            state: RefCell::default(),
            tiles,
            removed,
            main_cursor: Cell::default(),
            pointer_target: Cell::default(),
            space_consumed: Cell::default(),
            middle_consumed: Cell::default(),
            detail_cursor: Cell::default(),
            suppress_at: Cell::default(),
            detail: Cell::default(),
            detail_window: RefCell::default(),
            detail_timer: Timer::default(),
            requested_edge: Cell::default(),
            hovered: Cell::default(),
            blocked_hover: Cell::default(),
            preview_id: Cell::default(),
            screen_preview: ScreenPreviewHost::default(),
            preview_screen: RefCell::default(),
            preview_needed: Cell::default(),
            modifiers: Cell::new(ModifiersState::empty()),
            dismiss_timer: Timer::default(),
            hover_timer: Timer::default(),
            scroll_timer: Timer::default(),
            edge_timer: Timer::default(),
            landing_timer: Timer::default(),
            landing_scroll: Cell::default(),
            scroll_samples: RefCell::default(),
            scroll_report_timer: Timer::default(),
            pending_action: RefCell::new(None),
            exporting_for_pending: Cell::new(false),
            force_close: Cell::new(false),
            open_picker: RefCell::new(None),
        });

        let view = Rc::clone(&browser);
        window.on_document_opened(move |revision, ratios, is_ofd| {
            view.cancel_preview();
            view.blocked_hover.set(None);
            view.stop_landing();
            view.scroll_timer.stop();
            view.scroll_report_timer.stop();
            view.scroll_samples.take();
            view.clear_drag_ui();
            view.pending_action.borrow_mut().take();
            view.exporting_for_pending.set(false);
            view.force_close.set(false);
            let mut state = view.state.borrow_mut();
            state.revision = revision;
            state.pages = PageList::new(ratios.row_count());
            state.source_ratios = ratios.iter().collect();
            state.grid = None;
            state.drag = None;
            state.export_only = false;
            state.view.clear();
            state.reordered.clear();
            state.stamped_sources.clear();
            state.is_ofd = is_ofd;
            state.cache.clear();
            state.pending.retain(|(rev, _), _| *rev == revision);
            state.thumbnail_samples.clear();
            state.visible_since.clear();
            state.last_scroll_at = None;
            state.next_batch_id = state.next_batch_id.wrapping_add(1);
            let batch_id = state.next_batch_id;
            state.active_batch = if ratios.row_count() > 0 {
                Some(ThumbBatch::new(
                    batch_id,
                    BatchKind::FirstScreen,
                    Instant::now(),
                    0,
                ))
            } else {
                None
            };
            drop(state);
            crate::perf::log(
                "grid_opened",
                &format!(
                    "rev={revision} pages={} is_ofd={is_ofd} from_open={}ms",
                    ratios.row_count(),
                    crate::perf::since_open_ms(revision).unwrap_or(0)
                ),
            );
            if let Some(window) = view.window.upgrade() {
                window.set_thumbnail_report("".into());
                window.set_removed_visible(false);
                window.set_ofd_confirm_visible(false);
                window.set_unsaved_confirm_visible(false);
                window.set_info_dialog_visible(false);
                view.sync_page_meta(&window);
            }
        });

        let view = Rc::clone(&browser);
        window.on_set_stamped_pages(move |pages| {
            {
                let mut state = view.state.borrow_mut();
                state.stamped_sources = pages
                    .iter()
                    .filter(|&p| p > 0)
                    .map(|p| (p - 1) as usize)
                    .collect();
            }
            view.refresh();
        });

        let view = Rc::clone(&browser);
        window.on_thumbnail_window_changed(move || {
            let _ = view.refresh();
        });

        let view = Rc::clone(&browser);
        window.on_grid_moved(move || view.grid_moved(false));

        let view = Rc::clone(&browser);
        window.on_grid_scrolled(move || view.grid_moved(true));

        let view = Rc::clone(&browser);
        window.on_hover_thumbnail(move |position, inside, x, y, paper| {
            let page_info = {
                let state = view.state.borrow();
                if state.drag.is_some() {
                    return;
                }
                state.entry_slot(position as usize).map(|slot| {
                    let page = state.pages.entries[slot];
                    (slot, page.source_index, page.rotation)
                })
            };
            let Some((slot, source_index, rotation)) = page_info else {
                if !inside {
                    view.cancel_preview();
                }
                return;
            };
            let anchor = Anchor {
                target: HoverTarget::Grid(slot),
                source_index,
                rotation,
                x,
                y,
                paper: [paper.left, paper.top, paper.right, paper.bottom],
            };
            view.hover(anchor, inside);
        });

        let view = Rc::clone(&browser);
        window.on_hover_removed(move |source_page, inside, x, y, paper| {
            let source_index = if source_page > 0 {
                (source_page - 1) as usize
            } else {
                if !inside {
                    view.cancel_preview();
                }
                return;
            };
            let valid = {
                let state = view.state.borrow();
                state.drag.is_none() && source_index < state.source_ratios.len()
            };
            if !valid {
                if !inside {
                    view.cancel_preview();
                }
                return;
            }
            let anchor = Anchor {
                target: HoverTarget::Removed(source_index),
                source_index,
                rotation: Rotation::Deg0,
                x,
                y,
                paper: [paper.left, paper.top, paper.right, paper.bottom],
            };
            view.hover(anchor, inside);
        });

        let view = Rc::clone(&browser);
        window.on_cancel_preview(move || view.cancel_preview());
        let view = Rc::clone(&browser);
        window.on_close_detail(move || view.close_detail());
        let view = Rc::clone(&browser);
        window.on_zoom_step(zoom_step);
        window.on_zoom_changed(move || view.schedule_detail());

        // macOS 可能通过 DisplayLink 直接绘制，不经过 RedrawRequested。
        let view = Rc::downgrade(&browser);
        let _ = window.window().set_rendering_notifier(move |stage, _| {
            if matches!(stage, slint::RenderingState::AfterRendering) {
                if let Some(view) = view.upgrade() {
                    view.scroll_samples.borrow_mut().record_redraw();
                }
            }
        });

        let view = Rc::downgrade(&browser);
        window.window().on_winit_window_event(move |_, event| {
            let Some(view) = view.upgrade() else {
                return EventResult::Propagate;
            };
            if view.landing_timer.running()
                && matches!(
                    event,
                    WindowEvent::MouseWheel { .. }
                        | WindowEvent::MouseInput {
                            state: ElementState::Pressed,
                            ..
                        }
                        | WindowEvent::KeyboardInput { .. }
                        | WindowEvent::Resized(_)
                        | WindowEvent::Focused(false)
                )
            {
                view.stop_landing();
            }
            // 拖动开始后由窗口处理输入，源 PageTile 可能已随滚动回收。
            if view.state.borrow().drag.is_some() {
                match event {
                    WindowEvent::MouseWheel { delta, .. } => {
                        if let Some(window) = view.window.upgrade() {
                            let dy = match delta {
                                MouseScrollDelta::LineDelta(_, y) => y * 60.0,
                                MouseScrollDelta::PixelDelta(p) => {
                                    p.to_logical::<f32>(window.window().scale_factor() as f64).y
                                }
                            };
                            view.scroll_drag(-dy);
                        }
                        return EventResult::PreventDefault;
                    }
                    WindowEvent::MouseInput {
                        button: MouseButton::Left,
                        state: ElementState::Released,
                        ..
                    } => {
                        // 继续将 release 交给 Slint，以解除原 TouchArea 的按下状态。
                        view.finish_drag(true);
                        return EventResult::Propagate;
                    }
                    WindowEvent::KeyboardInput { event, .. } if event.state.is_pressed() => {
                        if event.logical_key == Key::Named(NamedKey::Escape) {
                            view.finish_drag(false);
                        }
                        return EventResult::PreventDefault;
                    }
                    WindowEvent::Focused(false) | WindowEvent::DroppedFile(_) => {
                        view.finish_drag(false)
                    }
                    WindowEvent::CursorLeft { .. } => view.finish_drag(false),
                    WindowEvent::MouseInput { .. } => return EventResult::PreventDefault,
                    _ => {}
                }
            }
            match event {
                WindowEvent::KeyboardInput {
                    event,
                    is_synthetic: false,
                    ..
                } if view.detail_key(
                    &event.logical_key,
                    event.state.is_pressed(),
                    event.repeat,
                ) =>
                {
                    return EventResult::PreventDefault;
                }
                WindowEvent::MouseInput {
                    button: MouseButton::Middle,
                    state,
                    ..
                } if view.detail_middle(*state) => {
                    return EventResult::PreventDefault;
                }
                WindowEvent::MouseWheel { .. }
                | WindowEvent::MouseInput { .. }
                | WindowEvent::Touch(_)
                    if view.detail_window.borrow().is_some() =>
                {
                    return EventResult::PreventDefault
                }
                WindowEvent::CursorMoved { position, .. } => {
                    if let Some(window) = view.window.upgrade() {
                        let p = position.to_logical::<f32>(window.window().scale_factor() as f64);
                        view.main_cursor.set(Some((p.x, p.y)));
                        if view.state.borrow().drag.is_some() {
                            view.drag_to(p.x, p.y);
                        }
                        if view.detail.get().is_some() {
                            view.detail_cursor.set(Some((p.x, p.y)));
                        }
                    }
                }
                WindowEvent::CursorLeft { .. } => {
                    view.main_cursor.set(None);
                    if view.detail_window.borrow().is_none() {
                        view.detail_cursor.set(None);
                    }
                    view.suppress_at.set(None);
                }
                WindowEvent::ScaleFactorChanged { .. } => {
                    // 跨屏时逻辑窗口尺寸可能不变，等 Slint 更新缩放比例后再补绘。
                    let weak = Rc::downgrade(&view);
                    Timer::single_shot(Duration::ZERO, move || {
                        if let Some(view) = weak.upgrade() {
                            view.refresh();
                        }
                    });
                }
                WindowEvent::DroppedFile(path) => {
                    view.dismiss_preview();
                    view.request_open_path(path.clone());
                    return EventResult::PreventDefault;
                }
                WindowEvent::ModifiersChanged(mods) => {
                    view.modifiers.set(mods.state());
                    return EventResult::Propagate;
                }
                WindowEvent::KeyboardInput { event, .. } if event.state.is_pressed() => {
                    if event.logical_key == Key::Named(NamedKey::Escape) {
                        if view.hovered.get().is_some() {
                            view.dismiss_preview();
                            return EventResult::PreventDefault;
                        }
                        if let Some(window) = view.window.upgrade() {
                            if window.get_unsaved_confirm_visible() {
                                window.invoke_cancel_unsaved_confirm();
                                return EventResult::PreventDefault;
                            }
                            if window.get_info_dialog_visible() {
                                window.set_info_dialog_visible(false);
                                return EventResult::PreventDefault;
                            }
                            if window.get_ofd_confirm_visible() {
                                window.invoke_cancel_export_confirm();
                                return EventResult::PreventDefault;
                            }
                            if window.get_removed_visible() {
                                window.set_removed_visible(false);
                                return EventResult::PreventDefault;
                            }
                        }
                    }
                    let mods = view.modifiers.get();
                    #[cfg(target_os = "macos")]
                    let primary = mods.super_key() && !mods.control_key() && !mods.alt_key();
                    #[cfg(not(target_os = "macos"))]
                    let primary = mods.control_key() && !mods.super_key() && !mods.alt_key();
                    if primary {
                        let can_handle = view.window.upgrade().is_some_and(|w| {
                            !w.get_busy()
                                && !w.get_range_input_focused()
                                && !w.get_ofd_confirm_visible()
                                && !w.get_unsaved_confirm_visible()
                                && !w.get_info_dialog_visible()
                        });
                        if can_handle {
                            if let Key::Character(ch) = &event.logical_key {
                                match ch.to_ascii_lowercase().as_str() {
                                    "z" if mods.shift_key() => {
                                        view.do_redo();
                                        return EventResult::PreventDefault;
                                    }
                                    "z" => {
                                        view.do_undo();
                                        return EventResult::PreventDefault;
                                    }
                                    "y" => {
                                        view.do_redo();
                                        return EventResult::PreventDefault;
                                    }
                                    "a" => {
                                        view.state.borrow_mut().pages.select_all(true);
                                        view.selection_changed();
                                        return EventResult::PreventDefault;
                                    }
                                    _ => {}
                                }
                            }
                        }
                    }
                }
                WindowEvent::Focused(false) if view.hovered.get().is_some() => {
                    view.dismiss_if_inactive();
                }
                WindowEvent::MouseWheel { .. } if view.hovered.get().is_some() => {
                    view.dismiss_preview();
                }
                WindowEvent::MouseInput {
                    state: ElementState::Pressed,
                    ..
                }
                | WindowEvent::Touch(_)
                    if view.hovered.get().is_some()
                        && !view.screen_preview.is_visible()
                        && !view
                            .window
                            .upgrade()
                            .is_some_and(|main| main.get_preview_visible()) =>
                {
                    view.dismiss_preview();
                }
                _ => {}
            }
            EventResult::Propagate
        });

        let view = Rc::downgrade(&browser);
        window.window().on_close_requested(move || {
            if let Some(view) = view.upgrade() {
                view.handle_close_requested()
            } else {
                slint::CloseRequestResponse::HideWindow
            }
        });

        let view = Rc::clone(&browser);
        window.on_confirm_discard_unsaved(move || {
            view.confirm_discard_unsaved();
        });

        let view = Rc::clone(&browser);
        window.on_confirm_export_unsaved(move || {
            view.confirm_export_unsaved();
        });

        let view = Rc::clone(&browser);
        window.on_cancel_unsaved_confirm(move || {
            view.cancel_unsaved_confirm();
        });

        let view = Rc::clone(&browser);
        window.on_preview_ready(move |revision, source_index, hover_id, image, error| {
            let current = {
                let mut state = view.state.borrow_mut();
                if state.preview_pending != Some(hover_id) {
                    return;
                }
                state.preview_pending = None;
                state.revision == revision
            };
            if let Some(window) = view.window.upgrade() {
                if current
                    && view.preview_id.get() == hover_id
                    && view
                        .detail
                        .get()
                        .or(view.hovered.get())
                        .is_some_and(|anchor| anchor.source_index == source_index as usize)
                {
                    if view.detail.get().is_some() {
                        if error.is_empty() && image.size().width > 0 {
                            if let Some(detail) = view.detail_window.borrow().as_ref() {
                                detail.set_preview_image(image.clone());
                            }
                            window.set_preview_image(image);
                        } else {
                            window.set_status_error(true);
                            view.requested_edge.set(0);
                            window.set_status(if error.is_empty() {
                                "页面预览失败".into()
                            } else {
                                error
                            });
                            if window.get_preview_image().size().width == 0 {
                                view.close_detail();
                            }
                        }
                    } else {
                        view.present_preview(&window, image, error);
                    }
                }
                view.request_preview(&window);
            }
        });

        let view = Rc::clone(&browser);
        window.on_thumbnail_ready(move |revision, source_index, image, loaded, elapsed| {
            let ui_recv_at = Instant::now();
            let source_index = source_index as usize;
            let timing = view.telemetry.take_tile_timing(revision, source_index);
            let mut completed_record: Option<TileRecord> = None;
            let live_summary = {
                let mut state = view.state.borrow_mut();
                let request = state.pending.remove(&(revision, source_index));
                let cancelled = !loaded && elapsed < 0;
                if let Some(request) = request.filter(|_| revision == state.revision && !cancelled)
                {
                    let first_seen = state.visible_since.remove(&source_index);
                    state
                        .cache
                        .insert(source_index, request.edge, image, loaded);
                    let (
                        dpi,
                        pixel_width,
                        pixel_height,
                        enqueued_at,
                        queue_ms,
                        engine_dur,
                        rgb8_dur,
                        ui_post_ms,
                        ofd_timings,
                    ) = match timing {
                        Some(t) => (
                            t.dpi,
                            t.pixel_width,
                            t.pixel_height,
                            t.enqueued_at,
                            dur_ms_u32(t.worker_start_at.saturating_duration_since(t.enqueued_at)),
                            t.engine_dur,
                            t.rgb8_dur,
                            dur_ms_u32(ui_recv_at.saturating_duration_since(t.worker_done_at)),
                            t.ofd_timings,
                        ),
                        None => (
                            0.0,
                            0,
                            0,
                            request.enqueued_at,
                            0,
                            Duration::from_millis(elapsed.max(0) as u64),
                            Duration::ZERO,
                            0,
                            None,
                        ),
                    };
                    let wait_dispatch_ms = first_seen
                        .map(|seen| dur_ms_u32(enqueued_at.saturating_duration_since(seen)));
                    let visible_ms_before_refresh = first_seen
                        .map(|seen| dur_ms_u32(ui_recv_at.saturating_duration_since(seen)));
                    if loaded {
                        crate::perf::log_first_tile_if_needed(
                            revision,
                            source_index,
                            request.edge,
                            elapsed,
                        );
                        state.thumbnail_samples.push_back(ThumbSample {
                            render_ms: elapsed.max(0),
                            visible_ms: visible_ms_before_refresh,
                            edge: request.edge,
                        });
                        if state.thumbnail_samples.len() > 24 {
                            state.thumbnail_samples.pop_front();
                        }
                    }
                    completed_record = Some(TileRecord {
                        source_index,
                        requested_edge: request.edge,
                        dpi,
                        pixel_width,
                        pixel_height,
                        visible_ms: visible_ms_before_refresh,
                        wait_dispatch_ms,
                        queue_ms,
                        engine_dur,
                        rgb8_dur,
                        ui_post_ms,
                        ui_apply_ms: 0,
                        loaded,
                        ofd_timings,
                    });
                    format_live_thumbnail_summary(&state.thumbnail_samples, request.edge)
                } else {
                    None
                }
            };
            if let Some(window) = view.window.upgrade() {
                if let Some(summary) = live_summary {
                    let size = window.window().size();
                    let scale = window.window().scale_factor();
                    let cols = window.get_grid_columns();
                    window.set_thumbnail_report(
                        format!(
                            "{summary}｜{} 线程，{cols} 列，{}×{} @{scale:.2}x",
                            thumbnails::worker_count(),
                            size.width,
                            size.height,
                        )
                        .into(),
                    );
                }
                if window.get_removed_visible() {
                    view.fill_removed();
                }
            }
            let outcome = view.refresh();
            let ui_apply_ms = dur_ms_u32(ui_recv_at.elapsed());
            let flushed = {
                let mut state = view.state.borrow_mut();
                if let Some(mut record) = completed_record {
                    if revision == state.revision {
                        record.ui_apply_ms = ui_apply_ms;
                        if let Some(v) = record.visible_ms.as_mut() {
                            *v = v.saturating_add(ui_apply_ms);
                        }
                        if let Some(batch) = state.active_batch.as_mut() {
                            if record.loaded && batch.first_tile_ms.is_none() {
                                batch.first_tile_ms = Some(dur_ms_u32(batch.started_at.elapsed()));
                            }
                            batch.records.push(record);
                        }
                    }
                }
                let should_flush = state.active_batch.as_ref().is_some_and(|batch| {
                    !batch.records.is_empty()
                        && (outcome.all_visible_ready || outcome.pending_count == 0)
                });
                if should_flush {
                    let batch = state.active_batch.take().unwrap();
                    let is_ofd = state.is_ofd;
                    let rev = state.revision;
                    Some((batch, is_ofd, rev))
                } else {
                    None
                }
            };
            if let Some((batch, is_ofd, rev)) = flushed {
                let ofd_stats = is_ofd
                    .then(|| view.telemetry.ofd_session_stats(rev))
                    .flatten();
                let batch_id = batch.id;
                let entry = format_thumb_batch(&batch, &outcome, is_ofd, ofd_stats);
                let report = {
                    let mut log = view.diagnostics.lock().unwrap();
                    log.push_batch(batch_id, entry);
                    log.format()
                };
                if let Some(window) = view.window.upgrade() {
                    window.set_report(report.into());
                }
                let flush_at = Instant::now();
                let diagnostics = Arc::clone(&view.diagnostics);
                let weak = view.window.clone();
                Timer::single_shot(Duration::ZERO, move || {
                    let paint_ms = flush_at.elapsed().as_millis();
                    let updated = diagnostics.lock().ok().and_then(|mut log| {
                        log.patch_batch(
                            batch_id,
                            "，末帧绘制 测量中…",
                            &format!("，末帧绘制 {paint_ms} ms"),
                        )
                        .then(|| log.format())
                    });
                    if let (Some(report), Some(window)) = (updated, weak.upgrade()) {
                        window.set_report(report.into());
                    }
                });
            }
        });

        let view = Rc::clone(&browser);
        window.on_toggle_page(move |position| {
            let shift = view.modifiers.get().shift_key();
            {
                let mut state = view.state.borrow_mut();
                if let Some(slot) = state.entry_slot(position as usize) {
                    state.pages.toggle_at(slot, shift);
                }
            }
            view.selection_changed();
        });

        let view = Rc::clone(&browser);
        window.on_rotate_page(move |position, clockwise| {
            view.cancel_preview();
            let changed = {
                let mut state = view.state.borrow_mut();
                state
                    .entry_slot(position as usize)
                    .is_some_and(|slot| state.pages.rotate_at(slot, clockwise))
            };
            if changed {
                view.layout_mutated(if clockwise {
                    "已顺时针旋转 90°"
                } else {
                    "已逆时针旋转 90°"
                });
            }
        });

        let view = Rc::clone(&browser);
        window.on_rotate_selected(move |clockwise| {
            view.cancel_preview();
            let count = view.state.borrow_mut().pages.rotate_selected(clockwise);
            if count > 0 {
                let dir = if clockwise { "顺时针" } else { "逆时针" };
                view.layout_mutated(&format!("已将 {count} 页{dir}旋转 90°"));
            }
        });

        let view = Rc::clone(&browser);
        window.on_remove_page(move |position| {
            view.cancel_preview();
            let removed = {
                let mut state = view.state.borrow_mut();
                state.entry_slot(position as usize).and_then(|slot| {
                    let source = state.pages.entries[slot].source_index;
                    state.pages.remove_at(slot).then_some(source)
                })
            };
            if let Some(source) = removed {
                view.layout_mutated(&format!(
                    "已移除原第 {} 页（可撤销，或点顶部「已移除」单独恢复）",
                    source + 1
                ));
            }
        });

        let view = Rc::clone(&browser);
        window.on_remove_selected(move || {
            view.cancel_preview();
            let count = view.state.borrow_mut().pages.remove_selected();
            if count > 0 {
                view.layout_mutated(&format!(
                    "已移除 {count} 页（可撤销，或点顶部「已移除」单独恢复）"
                ));
            }
        });

        let view = Rc::clone(&browser);
        window.on_undo(move || view.do_undo());

        let view = Rc::clone(&browser);
        window.on_redo(move || view.do_redo());

        let view = Rc::clone(&browser);
        window.on_reset_pages(move || {
            view.cancel_preview();
            if view.state.borrow_mut().pages.reset() {
                view.layout_mutated("已还原原始页序与方向");
            }
        });

        let view = Rc::clone(&browser);
        window.on_drag_start(move |slot, x, y| {
            view.stop_landing();
            view.flush_scroll_report();
            let Some(window) = view.window.upgrade() else {
                return;
            };
            let Some(tile) = view.tiles.iter().find(|tile| tile.index == slot) else {
                return;
            };
            view.cancel_preview();
            view.state.borrow_mut().drag = Some(DragState {
                from: slot as usize,
                target: None,
                x,
                y,
            });
            window.set_drag_image(tile.image);
            window.set_drag_page(slot + 1);
            view.drag_to(x, y);
        });

        let view = Rc::clone(&browser);
        window.on_select_all(move |selected| {
            let changed = view.state.borrow_mut().pages.select_all(selected);
            if let Some(window) = view.window.upgrade() {
                if !selected {
                    window.set_page_ranges("".into());
                }
                if changed {
                    window.set_status_error(false);
                    window.set_status(
                        if selected {
                            "已全选"
                        } else {
                            "已清空选择（可撤销）"
                        }
                        .into(),
                    );
                }
            }
            view.selection_changed();
        });

        let view = Rc::clone(&browser);
        window.on_invert_selection(move || {
            if view.state.borrow_mut().pages.invert_selection() {
                if let Some(window) = view.window.upgrade() {
                    window.set_status_error(false);
                    window.set_status("已反选（可撤销）".into());
                }
            }
            view.selection_changed();
        });

        let view = Rc::clone(&browser);
        window.on_set_export_only(move |enabled| {
            view.cancel_preview();
            {
                let mut state = view.state.borrow_mut();
                state.export_only = enabled && !state.pages.export_slots().is_empty();
            }
            if let Some(window) = view.window.upgrade() {
                window.invoke_reset_thumbnail_scroll();
            }
            view.layout_mutated(if enabled {
                "只显示将要导出的页，页号即导出后的页序"
            } else {
                "已显示全部页面"
            });
        });

        let view = Rc::clone(&browser);
        window.on_open_removed(move || {
            view.cancel_preview();
            if let Some(window) = view.window.upgrade() {
                view.fill_removed();
                let open = view.removed.row_count() > 0;
                window.set_removed_visible(open);
                if open {
                    view.refresh();
                }
            }
        });

        let view = Rc::clone(&browser);
        window.on_restore_page(move |source_page| {
            view.cancel_preview();
            let source = (source_page.max(1) - 1) as usize;
            if view.state.borrow_mut().pages.restore(source) {
                view.layout_mutated(&format!("已恢复原第 {source_page} 页"));
            }
        });

        let view = Rc::clone(&browser);
        window.on_restore_all(move || {
            view.cancel_preview();
            let count = view.state.borrow_mut().pages.restore_all();
            if count > 0 {
                view.layout_mutated(&format!("已恢复全部 {count} 个已移除页"));
            }
        });

        let view = Rc::clone(&browser);
        window.on_add_page_ranges(move || {
            if let Some(window) = view.window.upgrade() {
                match view.add_page_ranges(&window) {
                    Ok(0) => {
                        window.set_status_error(false);
                        window.set_status("输入的页面已选中".into());
                    }
                    Ok(added) => {
                        window.set_status_error(false);
                        window.set_status(format!("已追加 {added} 页").into());
                    }
                    Err(error) => {
                        window.set_status_error(true);
                        window.set_status(error.into());
                    }
                }
            }
        });

        browser
    }

    pub fn set_open_picker(&self, handler: impl Fn(&MainWindow) + 'static) {
        *self.open_picker.borrow_mut() = Some(Box::new(handler));
    }

    pub fn has_unsaved_edits(&self) -> bool {
        self.state.borrow().pages.has_unsaved_edits()
    }

    pub fn request_open_picker(&self) {
        self.guard_action(PendingAction::OpenPicker);
    }

    pub fn request_open_path(&self, path: PathBuf) {
        self.guard_action(PendingAction::OpenPath(path));
    }

    pub fn handle_close_requested(&self) -> slint::CloseRequestResponse {
        if self.force_close.get() || !self.has_unsaved_edits() {
            self.cancel_preview();
            self.screen_preview.destroy();
            return slint::CloseRequestResponse::HideWindow;
        }
        if let Some(window) = self.window.upgrade() {
            if !window.get_busy() {
                self.prompt_unsaved(&window, PendingAction::Close);
            }
        }
        slint::CloseRequestResponse::KeepWindowShown
    }

    pub fn finish_export(&self, revision: i32, succeeded: bool, exported: &[ExportPage]) {
        if succeeded {
            let mut state = self.state.borrow_mut();
            if state.revision == revision {
                state.pages.mark_exported(exported);
            }
        }
        if self.exporting_for_pending.replace(false) {
            let pending = self.pending_action.borrow_mut().take();
            if succeeded && !self.has_unsaved_edits() {
                if let (Some(window), Some(action)) = (self.window.upgrade(), pending) {
                    self.execute_pending_action(&window, action);
                }
            }
        }
    }

    pub fn cancel_pending_export(&self) {
        self.exporting_for_pending.set(false);
        self.pending_action.borrow_mut().take();
    }

    fn guard_action(&self, action: PendingAction) {
        let Some(window) = self.window.upgrade() else {
            return;
        };
        if self.has_unsaved_edits() {
            if !window.get_busy() {
                self.prompt_unsaved(&window, action);
            }
            return;
        }
        self.execute_pending_action(&window, action);
    }

    fn prompt_unsaved(&self, window: &MainWindow, action: PendingAction) {
        self.cancel_preview();
        let message = match &action {
            PendingAction::Close => {
                "当前文档有尚未导出的页面整理（旋转、调序或移除），关闭窗口将丢失这些修改。是否先导出？"
            }
            PendingAction::OpenPicker | PendingAction::OpenPath(_) => {
                "当前文档有尚未导出的页面整理（旋转、调序或移除），打开新文件将丢失这些修改。是否先导出？"
            }
        };
        self.exporting_for_pending.set(false);
        *self.pending_action.borrow_mut() = Some(action);
        window.set_unsaved_confirm_message(message.into());
        window.set_unsaved_confirm_visible(true);
    }

    fn execute_pending_action(&self, window: &MainWindow, action: PendingAction) {
        match action {
            PendingAction::Close => {
                self.force_close.set(true);
                self.cancel_preview();
                self.screen_preview.destroy();
                let _ = window.hide();
            }
            PendingAction::OpenPicker => {
                if let Some(handler) = self.open_picker.borrow().as_ref() {
                    handler(window);
                }
            }
            PendingAction::OpenPath(path) => {
                let _ = crate::submit(window, &self.worker, Job::Open(path));
            }
        }
    }

    fn confirm_discard_unsaved(&self) {
        self.exporting_for_pending.set(false);
        let action = self.pending_action.borrow_mut().take();
        if let Some(window) = self.window.upgrade() {
            window.set_unsaved_confirm_visible(false);
            if let Some(action) = action {
                self.execute_pending_action(&window, action);
            }
        }
    }

    fn confirm_export_unsaved(&self) {
        let Some(window) = self.window.upgrade() else {
            return;
        };
        window.set_unsaved_confirm_visible(false);
        if self.pending_action.borrow().is_none() {
            return;
        }
        self.exporting_for_pending.set(true);
        window.invoke_export_selection(window.get_is_ofd());
    }

    fn cancel_unsaved_confirm(&self) {
        self.exporting_for_pending.set(false);
        self.pending_action.borrow_mut().take();
        if let Some(window) = self.window.upgrade() {
            window.set_unsaved_confirm_visible(false);
        }
    }

    fn do_undo(&self) {
        self.cancel_preview();
        if self.state.borrow_mut().pages.undo() {
            self.layout_mutated("已撤销上一步整理操作");
        }
    }

    fn do_redo(&self) {
        self.cancel_preview();
        if self.state.borrow_mut().pages.redo() {
            self.layout_mutated("已重做整理操作");
        }
    }

    fn layout_mutated(&self, status: &str) {
        self.stop_landing();
        self.flush_scroll_report();
        {
            let mut state = self.state.borrow_mut();
            state.grid = None;
            state.reordered = state.pages.reordered_flags();
        }
        if let Some(window) = self.window.upgrade() {
            self.sync_page_meta(&window);
            window.set_status_error(false);
            window.set_status(status.into());
        }
        self.refresh();
    }

    fn sync_page_meta(&self, window: &MainWindow) {
        let removed_visible = {
            let mut state = self.state.borrow_mut();
            state.sync_view();
            window.set_page_count(state.pages.entries.len() as i32);
            window.set_selected_count(state.pages.selected_count() as i32);
            window.set_can_undo(state.pages.can_undo());
            window.set_can_redo(state.pages.can_redo());
            window.set_pages_modified(state.pages.is_modified());

            let exported = state.pages.export_pages();
            window.set_export_count(exported.len() as i32);
            window.set_export_only(state.export_only);
            window.set_export_summary(export_summary(state.pages.export_scope(), &exported).into());
            window.get_removed_visible()
        };
        if removed_visible {
            self.fill_removed();
            if self.removed.row_count() == 0 {
                window.set_removed_visible(false);
            }
        }
    }

    /// 已移除页列表；缩略图尽力取自缓存，不在缓存时只显示页码。
    fn fill_removed(&self) {
        let rows: Vec<RemovedPage> = {
            let mut state = self.state.borrow_mut();
            state
                .pages
                .removed_sources()
                .into_iter()
                .map(|source| {
                    let image = state
                        .cache
                        .get_for_display(source, Rotation::Deg0)
                        .and_then(|(_, image)| image);
                    RemovedPage {
                        source_page: (source + 1) as i32,
                        ready: image.is_some(),
                        image: image.unwrap_or_default(),
                    }
                })
                .collect()
        };
        self.removed.set_vec(rows);
    }

    /// 仅在导出所选页且区间较短时，给出可写进文件名的页码，例如 `3-9,12`。
    pub fn export_name_hint(&self) -> Option<String> {
        let state = self.state.borrow();
        if state.pages.export_scope() != ExportScope::Selected {
            return None;
        }
        let numbers: Vec<u32> = state
            .pages
            .export_pages()
            .iter()
            .map(|page| page.source_page)
            .collect();
        let ranges = format_ranges(&numbers, ",", "-");
        (ranges.chars().count() <= 40).then_some(ranges)
    }

    fn drag_to(self: &Rc<Self>, x: f32, y: f32) {
        let Some(window) = self.window.upgrade() else {
            return;
        };
        let left = x - window.get_grid_origin_x();
        let top = y - window.get_grid_origin_y();
        let height = window.get_grid_view_height();
        let inside =
            (0.0..window.get_grid_view_width()).contains(&left) && (0.0..height).contains(&top);
        let mut state = self.state.borrow_mut();
        let Some(mut drag) = state.drag else { return };
        drag.x = x;
        drag.y = y;
        let grid = state.grid.as_ref();
        drag.target = grid.filter(|_| inside).and_then(|grid| {
            grid.insertion_at(left, top + window.get_grid_scroll_top(), drag.target)
        });
        let guide = drag.target.and_then(|gap| {
            gap.move_destination(drag.from)?;
            let (x, y) = grid?.insertion_center(gap);
            Some(InsertionGuide {
                active: true,
                index: gap.index as i32,
                row: gap.row as i32,
                x,
                y,
                icon: "move-page".into(),
                label: "移至此处".into(),
            })
        });
        state.drag = Some(drag);
        drop(state);
        window.set_drag_x(x);
        window.set_drag_y(y);
        window.set_gap(guide.unwrap_or_default());

        let speed = if inside {
            edge_scroll_step(top, height)
        } else {
            0.0
        };
        if speed == 0.0 {
            self.edge_timer.stop();
        } else if !self.edge_timer.running() {
            let weak = Rc::downgrade(self);
            self.edge_timer
                .start(TimerMode::Repeated, Duration::from_millis(16), move || {
                    let Some(view) = weak.upgrade() else { return };
                    let Some(window) = view.window.upgrade() else {
                        return;
                    };
                    let drag = view.state.borrow().drag;
                    if let Some(drag) = drag {
                        let y = drag.y - window.get_grid_origin_y();
                        view.scroll_drag(edge_scroll_step(y, window.get_grid_view_height()));
                    } else {
                        view.edge_timer.stop();
                    }
                });
        }
    }

    fn scroll_drag(&self, delta: f32) {
        let Some(window) = self.window.upgrade() else {
            return;
        };
        let max = (window.get_grid_content_height() - window.get_grid_view_height()).max(0.0);
        let top = window.get_grid_scroll_top();
        let next = (top + delta).clamp(0.0, max);
        if next != top {
            window.invoke_scroll_thumbnail_grid(next);
        } else {
            self.edge_timer.stop();
        }
    }

    fn clear_drag_ui(&self) {
        self.edge_timer.stop();
        if let Some(window) = self.window.upgrade() {
            window.set_gap(InsertionGuide::default());
            window.set_drag_page(0);
            window.set_drag_image(Image::default());
        }
    }

    fn finish_drag(self: &Rc<Self>, commit: bool) {
        // 最后一次滚轮事件可能还没触发 Slint 的 changed 回调。
        let drag = self.state.borrow().drag;
        if let Some(drag) = drag.filter(|_| commit) {
            self.drag_to(drag.x, drag.y);
        }
        let moved = {
            let mut state = self.state.borrow_mut();
            state.drag.take().filter(|_| commit).and_then(|drag| {
                let dest = drag.target?.move_destination(drag.from)?;
                let from = state.entry_slot(drag.from)?;
                let to = state.entry_slot(dest)?;
                state.pages.move_page(from, to).then_some((drag.from, dest))
            })
        };
        let (Some((from, dest)), Some(window)) = (moved, self.window.upgrade()) else {
            self.clear_drag_ui();
            return;
        };
        // 数据已提交，但 Slint 模型仍是旧布局。只保存可见页，以原页身份配对。
        let old: HashMap<_, _> = self
            .tiles
            .iter()
            .map(|tile| {
                (
                    tile.source_page,
                    (tile.index, window.invoke_grid_paper_bounds(tile)),
                )
            })
            .collect();
        let landing = Landing {
            active: true,
            index: dest as i32,
            image: window.get_drag_image(),
            start_x: window.get_ghost_x() + 4.0,
            start_y: window.get_ghost_y() + 4.0,
            guide: window.get_gap(),
            ..Default::default()
        };
        self.clear_drag_ui();
        self.layout_mutated(&format!("已将第 {} 页移至第 {} 位", from + 1, dest + 1));
        self.start_landing(&window, old, landing);
    }

    fn stop_landing(&self) {
        if self.landing_timer.running() {
            self.landing_timer.stop();
            if let Some(window) = self.window.upgrade() {
                window.set_landing(Landing::default());
            }
        }
    }

    fn start_landing(
        self: &Rc<Self>,
        window: &MainWindow,
        old: HashMap<i32, (i32, ThumbnailBounds)>,
        mut landing: Landing,
    ) {
        // 在行首/行尾或整页阅读的屏幕边缘释放时，可能看不到新槽位。
        // 仅滚动让新页露出至少三分之一，避免把正在阅读的位置直接拉到顶端。
        let dest = landing.index as usize;
        let height = window.get_grid_view_height();
        let scroll = window.get_grid_scroll_top();
        let next = {
            let state = self.state.borrow();
            let Some(grid) = &state.grid else { return };
            if dest >= state.view.len() || height <= 0.0 {
                return;
            }
            let top = grid.top(dest);
            let h = grid.row_paper_height(dest);
            let margin = height.min(h) / 3.0;
            scroll
                .clamp(top + margin - height, top + h - margin)
                .clamp(0.0, (grid.height() - height).max(0.0))
        };
        if (next - scroll).abs() > 0.5 {
            window.invoke_scroll_thumbnail_grid(next);
            self.refresh();
            landing.guide.active = false;
        }
        let Some(target) = self.tiles.iter().find(|t| t.index == landing.index) else {
            return;
        };
        if landing.image.size().width == 0 {
            landing.image = target.image.clone();
        }
        if landing.image.size().width == 0 {
            return;
        }
        landing.paper = window.invoke_grid_paper_bounds(target);
        let cols = window.get_grid_columns().max(1);
        let mut motions = Vec::with_capacity(self.tiles.row_count());
        for tile in self.tiles.iter() {
            let mut motion = TileMotion::default();
            if tile.index != landing.index {
                if let Some((index, before)) = old.get(&tile.source_page) {
                    let same_row = *index / cols == tile.index / cols;
                    let after = window.invoke_grid_paper_bounds(tile);
                    let dy = before.top - after.top;
                    if cols > 1 && same_row {
                        motion.dx = before.left - after.left;
                        motion.dy = dy.clamp(-32.0, 32.0);
                    } else {
                        motion.dy = dy.clamp(-22.0, 22.0);
                        motion.fade = cols > 1 && !same_row;
                    }
                } else {
                    motion.fade = true;
                }
            }
            motions.push(motion);
        }
        landing.motions = Rc::new(VecModel::from(motions)).into();
        self.landing_scroll.set(window.get_grid_scroll_top());
        window.invoke_begin_landing();
        window.set_landing(landing);
        let weak = window.as_weak();
        self.landing_timer.start(
            TimerMode::SingleShot,
            Duration::from_millis(600),
            move || {
                if let Some(window) = weak.upgrade() {
                    window.set_landing(Landing::default());
                }
            },
        );
    }

    fn grid_moved(self: &Rc<Self>, scrolling: bool) {
        let started = Instant::now();
        if self.landing_timer.running()
            && (!scrolling
                || self
                    .window
                    .upgrade()
                    .is_some_and(|w| w.get_grid_scroll_top() != self.landing_scroll.get()))
        {
            self.stop_landing();
        }
        self.cancel_preview();
        self.blocked_hover.set(None);
        let debounce = {
            let mut state = self.state.borrow_mut();
            let debounce = state.is_ofd
                || self
                    .window
                    .upgrade()
                    .is_some_and(|w| w.get_grid_columns() == 1);
            if debounce {
                state.last_scroll_at.get_or_insert_with(Instant::now);
            }
            debounce
        };
        if debounce {
            let view = Rc::downgrade(self);
            self.scroll_timer
                .start(TimerMode::SingleShot, SCROLL_IDLE, move || {
                    if let Some(view) = view.upgrade() {
                        let _ = view.refresh();
                    }
                });
        }
        // Slint 自行平移滚动内容。只有可见槽位改变才重建模型，补图和布局变化仍强制刷新。
        let skip = scrolling
            && self.window.upgrade().is_some_and(|window| {
                let state = self.state.borrow();
                state.grid.as_ref().is_some_and(|grid| {
                    let range = grid.visible(
                        window.get_grid_scroll_top(),
                        window.get_grid_view_height(),
                        state.view.len(),
                    );
                    !range.is_empty()
                        && range.len() == self.tiles.row_count()
                        && self
                            .tiles
                            .row_data(0)
                            .is_some_and(|tile| tile.index as usize == range.start)
                })
            });
        if !skip {
            self.refresh();
        }
        let drag = self.state.borrow().drag;
        if let Some(drag) = drag {
            self.drag_to(drag.x, drag.y);
        }
        if scrolling && drag.is_none() {
            self.scroll_samples
                .borrow_mut()
                .record_scroll(started.elapsed(), skip);
            let weak = Rc::downgrade(self);
            self.scroll_report_timer.start(
                TimerMode::SingleShot,
                Duration::from_millis(180),
                move || {
                    if let Some(view) = weak.upgrade() {
                        view.flush_scroll_report();
                    }
                },
            );
        }
    }

    fn flush_scroll_report(&self) {
        self.scroll_report_timer.stop();
        let Some(window) = self.window.upgrade() else {
            return;
        };
        let samples = self.scroll_samples.take();
        let reordered = self.state.borrow().reordered.contains(&true);
        if let Some(line) = samples.summary(window.get_grid_columns(), reordered) {
            let report = {
                let mut log = self.diagnostics.lock().unwrap();
                log.push(line);
                log.format()
            };
            window.set_report(report.into());
        }
    }

    // 按下与松开可能分属主窗和精确预览窗，只在按下时切换。
    fn detail_middle(self: &Rc<Self>, state: ElementState) -> bool {
        if state == ElementState::Released {
            return self.middle_consumed.replace(false);
        }
        let handled = if self.detail.get().is_some() {
            self.close_detail();
            true
        } else {
            self.open_detail()
        };
        self.middle_consumed.set(handled);
        handled
    }

    fn detail_key(self: &Rc<Self>, key: &Key, pressed: bool, repeat: bool) -> bool {
        let space = *key == Key::Named(NamedKey::Space);
        let active = self.detail.get().is_some();
        if space && !pressed {
            return self.space_consumed.replace(false) || active;
        }
        if repeat {
            return active || (space && self.space_consumed.get());
        }
        if active {
            if pressed
                && ((space && self.modifiers.get().is_empty())
                    || *key == Key::Named(NamedKey::Escape))
            {
                self.space_consumed.set(space);
                self.close_detail();
            }
            return true;
        }
        if space && self.modifiers.get().is_empty() {
            let opened = self.open_detail_from_space();
            self.space_consumed.set(opened);
            return opened;
        }
        false
    }

    fn open_detail_from_space(self: &Rc<Self>) -> bool {
        !self
            .window
            .upgrade()
            .is_some_and(|w| w.get_range_input_focused())
            && self.open_detail()
    }

    // 滚动会取消悬停，但静止指针未必再收到 TouchArea 的移入事件。
    // 仅在主动放大时重新命中可见纸面，不启动或重置多列的悬停定时器。
    fn grid_anchor_at_cursor(&self, window: &MainWindow) -> Option<Anchor> {
        let (x, y) = self.main_cursor.get()?;
        let top = window.get_grid_origin_y();
        if window.get_removed_visible() || !(top..top + window.get_grid_view_height()).contains(&y) {
            return None;
        }
        let state = self.state.borrow();
        self.tiles.iter().find_map(|tile| {
            let position = tile.index as usize;
            let b = window.invoke_grid_paper_bounds(tile);
            if !(b.left..b.right).contains(&x) || !(b.top..b.bottom).contains(&y) {
                return None;
            }
            let slot = state.entry_slot(position)?;
            let page = state.pages.entries[slot];
            Some(Anchor {
                target: HoverTarget::Grid(slot),
                source_index: page.source_index,
                rotation: page.rotation,
                x,
                y,
                paper: [b.left, b.top, b.right, b.bottom],
            })
        })
    }

    fn open_detail(self: &Rc<Self>) -> bool {
        let Some(window) = self.window.upgrade() else {
            return false;
        };
        if window.get_busy()
            || window.get_info_dialog_visible()
            || window.get_ofd_confirm_visible()
            || window.get_unsaved_confirm_visible()
            || self.state.borrow().drag.is_some()
        {
            return false;
        }
        let Some(anchor) = self
            .pointer_target
            .get()
            .or_else(|| self.grid_anchor_at_cursor(&window))
        else {
            return false;
        };
        let mut state = self.state.borrow_mut();
        let page = match anchor.target {
            HoverTarget::Grid(slot)
                if !window.get_removed_visible()
                    && state.pages.entries.get(slot).is_some_and(|entry| {
                        entry.source_index == anchor.source_index
                            && entry.rotation == anchor.rotation
                    }) =>
            {
                let Ok(position) = state.view.binary_search(&slot) else {
                    return false;
                };
                position + 1
            }
            HoverTarget::Removed(source) if window.get_removed_visible() => source + 1,
            _ => return false,
        };
        let ratio = state.ratio_for_source(anchor.source_index, anchor.rotation);
        let image = if self.screen_preview.is_visible() {
            self.screen_preview.image()
        } else if window.get_preview_visible() {
            Some(window.get_preview_image())
        } else {
            state
                .cache
                .get_for_display(anchor.source_index, anchor.rotation)
                .and_then(|(_, img)| img)
        };
        drop(state);
        self.cancel_preview();
        self.detail.set(Some(anchor));
        self.detail_cursor.set(Some((anchor.x, anchor.y)));
        window.set_preview_image(image.unwrap_or_default());
        window.set_preview_aspect(1.0 / ratio);
        window.set_detail_page(page as i32);
        window.set_detail_zoom(1.0);
        window.set_pan_x(0.0);
        window.set_pan_y(0.0);
        let external = self.show_detail_window(&window, anchor);
        window.set_detail_visible(!external);
        self.render_detail();
        true
    }

    fn show_detail_window(self: &Rc<Self>, main: &MainWindow, anchor: Anchor) -> bool {
        let Some(detail) = crate::screen_preview::detail_window(main.window(), anchor.x, anchor.y)
        else {
            return false;
        };
        let id = self.preview_id.get();
        let weak = Rc::downgrade(self);
        let current = move || weak.upgrade().filter(|v| v.preview_id.get() == id);
        detail.set_preview_image(main.get_preview_image());
        detail.set_preview_aspect(main.get_preview_aspect());
        detail.set_detail_page(main.get_detail_page());
        detail.set_removed_visible(main.get_removed_visible());
        detail.on_zoom_step(zoom_step);
        let view = current.clone();
        detail.on_zoom_changed(move || {
            if let Some(view) = view() {
                view.schedule_detail();
            }
        });
        let view = current.clone();
        detail.on_close_detail(move || {
            if let Some(view) = view() {
                view.close_detail();
            }
        });
        let view = current.clone();
        detail.window().on_close_requested(move || {
            if let Some(view) = view() {
                view.close_detail();
            }
            slint::CloseRequestResponse::KeepWindowShown
        });
        let mut received_cursor = false;
        let mut focused = false;
        detail.window().on_winit_window_event(move |window, event| {
            let Some(view) = current() else {
                return EventResult::PreventDefault;
            };
            match event {
                WindowEvent::MouseInput {
                    button: MouseButton::Middle,
                    state,
                    ..
                } => {
                    view.detail_middle(*state);
                    return EventResult::PreventDefault;
                }
                WindowEvent::ModifiersChanged(mods) => view.modifiers.set(mods.state()),
                WindowEvent::KeyboardInput {
                    event,
                    is_synthetic: false,
                    ..
                } => {
                    view.detail_key(&event.logical_key, event.state.is_pressed(), event.repeat);
                    return EventResult::PreventDefault;
                }
                WindowEvent::CursorMoved { position, .. } => {
                    received_cursor = true;
                    let p = position.to_logical::<f32>(window.scale_factor() as f64);
                    if let Some(main) = view.window.upgrade() {
                        view.detail_cursor
                            .set(crate::screen_preview::cursor_between(
                                window,
                                main.window(),
                                p.x,
                                p.y,
                            ));
                    }
                }
                // winit 的滚轮事件不含位置，新窗尚无 CursorMoved 时沿用触发空格的坐标。
                WindowEvent::MouseWheel { delta, .. } if !received_cursor => {
                    let scale = window.scale_factor();
                    let size = window.size().to_logical(scale);
                    let (x, y) = view
                        .window
                        .upgrade()
                        .and_then(|main| {
                            crate::screen_preview::cursor_between(
                                main.window(),
                                window,
                                anchor.x,
                                anchor.y,
                            )
                        })
                        .unwrap_or((size.width / 2.0, size.height / 2.0));
                    let delta_y = match delta {
                        MouseScrollDelta::LineDelta(_, y) => y * 60.0,
                        MouseScrollDelta::PixelDelta(p) => p.to_logical::<f32>(scale as f64).y,
                    };
                    window.dispatch_event(slint::platform::WindowEvent::PointerScrolled {
                        position: slint::LogicalPosition::new(x, y),
                        delta_x: 0.0,
                        delta_y,
                    });
                    return EventResult::PreventDefault;
                }
                WindowEvent::CursorLeft { .. } => view.detail_cursor.set(None),
                WindowEvent::Focused(active) => {
                    if focused && !active {
                        view.dismiss_if_inactive();
                    }
                    focused = *active;
                }
                WindowEvent::Resized(_) | WindowEvent::ScaleFactorChanged { .. } => {
                    view.schedule_detail();
                }
                _ => {}
            }
            EventResult::Propagate
        });
        if let Err(error) = detail.show() {
            eprintln!("无法打开精确预览窗：{error}");
            return false;
        }
        detail.window().with_winit_window(|native| {
            #[cfg(target_os = "windows")]
            {
                use slint::winit_030::winit::platform::windows::WindowExtWindows;
                native.set_skip_taskbar(true);
            }
            native.focus_window();
        });
        self.detail_window.replace(Some(detail));
        true
    }

    fn render_detail(&self) {
        let (Some(window), Some(anchor)) = (self.window.upgrade(), self.detail.get()) else {
            return;
        };
        let (current_zoom, width, height, scale) =
            if let Some(detail) = self.detail_window.borrow().as_ref() {
                (
                    detail.get_detail_zoom(),
                    detail.get_fit_width(),
                    detail.get_fit_height(),
                    detail.window().scale_factor(),
                )
            } else {
                (
                    window.get_detail_zoom(),
                    window.get_fit_width(),
                    window.get_fit_height(),
                    window.window().scale_factor(),
                )
            };
        // 部分窗口管理器异步分配首帧尺寸，等待 Resized 后再补绘。
        if width <= 2.0 && height <= 2.0 {
            return;
        }
        // 按档补绘，达到像素预算后更高倍率直接复用当前图像。
        let zoom = [1.0, 1.5, 2.0, 3.0, 4.0]
            .into_iter()
            .find(|&level| level >= current_zoom)
            .unwrap_or(4.0);
        let size = PreviewSize::from_logical(width, height, scale * zoom);
        let (pixels, edge) = PreviewMode::Detail.limits();
        let capped = f64::from(size.width.max(size.height)) >= edge
            || f64::from(size.width) * f64::from(size.height) >= pixels;
        let edge = if capped {
            u32::MAX
        } else {
            size.width.max(size.height)
        };
        // 新窗 show 后的初始 Resized 和缩放事件可能指向同一批像素。
        if edge <= self.requested_edge.get() {
            return;
        }
        self.requested_edge.set(edge);
        self.preview_needed
            .set(Some((anchor.source_index, size, anchor.rotation)));
        self.request_preview(&window);
    }

    fn schedule_detail(self: &Rc<Self>) {
        let view = Rc::downgrade(self);
        self.detail_timer.start(
            TimerMode::SingleShot,
            Duration::from_millis(180),
            move || {
                if let Some(view) = view.upgrade() {
                    view.render_detail();
                }
            },
        );
    }

    fn close_detail(&self) {
        if let Some(anchor) = self.detail.get() {
            let cursor = self.detail_cursor.take();
            self.cancel_preview();
            self.suppress_at.set(cursor);
            if let Some((x, y)) = cursor {
                let [left, top, right, bottom] = anchor.paper;
                if (left..=right).contains(&x) && (top..=bottom).contains(&y) {
                    self.pointer_target.set(Some(Anchor { x, y, ..anchor }));
                }
            }
        }
    }

    fn hover(self: &Rc<Self>, anchor: Anchor, inside: bool) {
        if self.detail.get().is_some() {
            return;
        }
        if inside {
            self.pointer_target.set(Some(anchor));
            // 关闭后系统可能把静止指针重新送给另一张缩略图。
            if self
                .suppress_at
                .take()
                .is_some_and(|(x, y)| (anchor.x - x).abs() < 2.0 && (anchor.y - y).abs() < 2.0)
            {
                self.blocked_hover.set(Some((anchor.target, true)));
            }
        } else if self
            .pointer_target
            .get()
            .is_some_and(|a| a.target == anchor.target)
        {
            self.pointer_target.set(None);
        }
        // 单列只记录指针位置，供空格和中键主动放大。已移除列表仍可悬停预览。
        if matches!(anchor.target, HoverTarget::Grid(_))
            && self.window.upgrade().is_some_and(|w| w.get_grid_columns() == 1)
        {
            return;
        }
        if let Some((target, reentered)) = self.blocked_hover.get() {
            if anchor.target == target {
                // 关闭独立预览时，系统会把静止的鼠标重新送入主窗。
                if inside {
                    self.blocked_hover.set(Some((target, true)));
                } else if reentered {
                    self.blocked_hover.set(None);
                }
                return;
            }
            if inside {
                self.blocked_hover.set(None);
            }
        }
        let same_page = self
            .hovered
            .get()
            .is_some_and(|old| old.target == anchor.target && old.rotation == anchor.rotation);
        if !inside {
            if same_page {
                self.cancel_preview();
            }
            return;
        }
        if same_page {
            self.hovered.set(Some(anchor));
            return;
        }
        self.cancel_preview();
        self.pointer_target.set(Some(anchor));
        self.hovered.set(Some(anchor));
        let view = Rc::downgrade(self);
        self.hover_timer
            .start(TimerMode::SingleShot, HOVER_DELAY, move || {
                if let Some(view) = view.upgrade() {
                    view.show_preview();
                }
            });
    }

    fn cancel_preview(&self) {
        self.suppress_at.set(None);
        self.detail_timer.stop();
        self.requested_edge.set(0);
        let was_detail = self.detail.take().is_some();
        let external = self.detail_window.take();
        let was_external = external.is_some();
        if let Some(detail) = external {
            let main = self.window.clone();
            detail.set_preview_image(Image::default());
            // 退出当前事件回调后再销毁原生窗口，避免重入。
            Timer::single_shot(Duration::ZERO, move || {
                // 失焦关闭时不抢回其他应用的焦点。
                let restore = detail.window().with_winit_window(|w| w.has_focus()) == Some(true);
                let _ = detail.hide();
                drop(detail);
                if restore {
                    if let Some(main) = main.upgrade() {
                        main.window().with_winit_window(|w| w.focus_window());
                    }
                }
                crate::memory::trim();
            });
        }
        self.pointer_target.set(None);
        self.hover_timer.stop();
        self.dismiss_timer.stop();
        self.hovered.set(None);
        self.preview_id.set(self.preview_id.get().wrapping_add(1));
        self.preview_needed.set(None);
        self.preview_screen.borrow_mut().take();
        self.screen_preview.hide();
        if let Some(window) = self.window.upgrade() {
            if window.get_preview_visible() || was_detail {
                window.set_detail_visible(false);
                window.set_preview_visible(false);
                window.set_preview_image(Image::default());
                if was_detail && !was_external {
                    crate::memory::trim();
                }
            }
        }
    }

    fn dismiss_preview(self: &Rc<Self>) {
        if !self.dismiss_timer.running() {
            let view = Rc::downgrade(self);
            self.dismiss_timer
                .start(TimerMode::SingleShot, Duration::ZERO, move || {
                    if let Some(view) = view.upgrade() {
                        if let Some(anchor) = view.hovered.get() {
                            view.blocked_hover.set(Some((anchor.target, false)));
                        }
                        let target = view.pointer_target.get();
                        view.cancel_preview();
                        view.pointer_target.set(target);
                    }
                });
        }
    }

    fn dismiss_if_inactive(self: &Rc<Self>) {
        let view = Rc::downgrade(self);
        let hover_id = self.preview_id.get();
        // 主窗和预览窗的焦点事件可能先后到达。
        Timer::single_shot(Duration::from_millis(80), move || {
            let Some(view) = view
                .upgrade()
                .filter(|view| view.preview_id.get() == hover_id)
            else {
                return;
            };
            let focused = |window: &slint::Window| {
                window.with_winit_window(|native| native.has_focus()) == Some(true)
            };
            if !view
                .window
                .upgrade()
                .is_some_and(|main| focused(main.window()))
                && !view.screen_preview.has_focus()
                && !view
                    .detail_window
                    .borrow()
                    .as_ref()
                    .is_some_and(|d| focused(d.window()))
            {
                if view.detail.get().is_some() {
                    view.close_detail();
                } else {
                    view.dismiss_preview();
                }
            }
        });
    }

    fn show_preview(self: &Rc<Self>) {
        let (Some(window), Some(anchor)) = (self.window.upgrade(), self.hovered.get()) else {
            return;
        };
        if window.get_busy()
            || self.scroll_timer.running()
            || self.state.borrow().drag.is_some()
            || window
                .window()
                .with_winit_window(|native| native.has_focus())
                == Some(false)
        {
            return;
        }
        let (ratio, thumbnail) = {
            let mut state = self.state.borrow_mut();
            let ratio = match anchor.target {
                HoverTarget::Grid(slot) => {
                    if slot >= state.pages.entries.len() {
                        return;
                    }
                    state.ratio_for_slot(slot)
                }
                HoverTarget::Removed(source) => {
                    if !window.get_removed_visible() || source >= state.source_ratios.len() {
                        return;
                    }
                    state.ratio_for_source(source, anchor.rotation)
                }
            };
            let thumbnail = state
                .cache
                .get_for_display(anchor.source_index, anchor.rotation)
                .and_then(|(_, img)| img);
            (ratio, thumbnail)
        };
        let [left, top, right, bottom] = anchor.paper;
        window.set_anchor_x(anchor.x);
        window.set_anchor_y(anchor.y);
        window.set_anchor_paper(ThumbnailBounds {
            left,
            top,
            right,
            bottom,
        });
        window.set_preview_aspect(1.0 / ratio);
        let screen = Screen::for_window(window.window(), anchor.x, anchor.y, left, right);
        let size = if let Some(screen) = screen {
            let size = screen.size();
            self.preview_screen.replace(Some(screen));
            size
        } else {
            if let Some(image) = thumbnail.filter(|image| image.size().width > 0) {
                Self::show_window_overlay(&window, image);
            }
            PreviewSize::from_logical(
                window.get_preview_max_width(),
                window.get_preview_max_height(),
                window.window().scale_factor(),
            )
        };
        self.preview_needed
            .set(Some((anchor.source_index, size, anchor.rotation)));
        self.request_preview(&window);
    }

    fn request_preview(&self, window: &MainWindow) {
        if let Some((source_index, size, rotation)) = self.preview_needed.get() {
            let mut state = self.state.borrow_mut();
            if state.preview_pending.is_none() && !window.get_busy() {
                self.preview_needed.set(None);
                let hover_id = self.preview_id.get();
                if self
                    .worker
                    .send(Job::Preview(
                        state.revision,
                        source_index,
                        size,
                        hover_id,
                        rotation,
                        if self.detail.get().is_some() {
                            PreviewMode::Detail
                        } else {
                            PreviewMode::Hover
                        },
                    ))
                    .is_ok()
                {
                    state.preview_pending = Some(hover_id);
                } else {
                    window.set_status_error(true);
                    window.set_status("后台任务已退出，请重新启动程序".into());
                }
            }
        }
    }

    fn present_preview(
        self: &Rc<Self>,
        window: &MainWindow,
        image: Image,
        error: slint::SharedString,
    ) {
        let screen = self.preview_screen.borrow_mut().take();
        if window
            .window()
            .with_winit_window(|native| native.has_focus())
            == Some(false)
        {
            return;
        }
        if !error.is_empty() {
            window.set_status_error(true);
            window.set_status(error);
            return;
        }
        if image.size().width == 0 || image.size().height == 0 {
            return;
        }
        if let Some(screen) = screen {
            let view = Rc::downgrade(self);
            let hover_id = self.preview_id.get();
            match self
                .screen_preview
                .show(screen, image.clone(), move |action| {
                    if let Some(view) = view
                        .upgrade()
                        .filter(|view| view.preview_id.get() == hover_id)
                    {
                        let opened = match action {
                            PreviewAction::Dismiss => {
                                view.dismiss_preview();
                                return;
                            }
                            PreviewAction::Space => {
                                view.detail_key(&Key::Named(NamedKey::Space), true, false)
                            }
                            PreviewAction::Middle => view.detail_middle(ElementState::Pressed),
                        };
                        if opened && view.detail_window.borrow().is_none() {
                            if let Some(main) = view.window.upgrade() {
                                main.window()
                                    .with_winit_window(|native| native.focus_window());
                            }
                        }
                    }
                }) {
                Ok(()) => return,
                Err(error) => eprintln!("无法打开独立预览：{error}"),
            }
        }
        Self::show_window_overlay(window, image);
    }

    fn show_window_overlay(window: &MainWindow, image: Image) {
        window.set_preview_aspect(Self::image_aspect(&image));
        window.set_preview_image(image);
        window.set_preview_visible(true);
    }

    fn image_aspect(image: &Image) -> f32 {
        let size = image.size();
        if size.width > 0 && size.height > 0 {
            size.width as f32 / size.height as f32
        } else {
            0.707
        }
    }

    pub fn export_pages(&self, window: &MainWindow) -> Result<Vec<ExportPage>, String> {
        if !window.get_page_ranges().trim().is_empty() {
            self.add_page_ranges(window)?;
        }
        let pages = self.state.borrow().pages.export_pages();
        if pages.is_empty() {
            return Err("请选择要导出的页面，或先旋转/调整页序".into());
        }
        Ok(pages)
    }

    fn add_page_ranges(&self, window: &MainWindow) -> Result<usize, String> {
        let added = self
            .state
            .borrow_mut()
            .pages
            .add_range(&window.get_page_ranges())?;
        window.set_page_ranges("".into());
        self.selection_changed();
        Ok(added)
    }

    fn selection_changed(&self) {
        if let Some(window) = self.window.upgrade() {
            self.sync_page_meta(&window);
            self.refresh();
        }
    }

    fn refresh(&self) -> RefreshOutcome {
        let Some(window) = self.window.upgrade() else {
            return RefreshOutcome {
                all_visible_ready: false,
                visible_count: 0,
                columns: 0,
                window_width: 0,
                window_height: 0,
                scale: 1.0,
                pending_count: 0,
            };
        };
        let now = Instant::now();
        let win_size = window.window().size();
        let (thumbnails, content_height, scroll_target, outcome) = {
            let mut state = self.state.borrow_mut();
            let total = state.view.len();
            let columns = window.get_grid_columns().max(1) as usize;
            let paper_width = window.get_paper_width().max(1.0);
            let view_height = window.get_grid_layout_height();
            let scroll = window.get_grid_scroll_top();
            let mut scroll_target = None;
            if !state
                .grid
                .as_ref()
                .is_some_and(|grid| grid.matches(columns, paper_width, view_height))
            {
                let ratios = state.effective_ratios();
                let grid = Grid::new(columns, paper_width, view_height, &ratios);
                if let Some(old) = &state.grid {
                    let page = old.visible(scroll, 1.0, total).start;
                    if page < total && scroll > 0.0 {
                        scroll_target = Some(grid.top(page));
                    }
                }
                state.grid = Some(grid);
            }
            let grid = state.grid.as_ref().unwrap();
            let content_height = grid.height();
            let max_scroll = (content_height - window.get_grid_view_height()).max(0.0);
            let visible = grid.visible(
                scroll_target.unwrap_or(scroll).min(max_scroll),
                window.get_grid_view_height(),
                total,
            );
            let mut visible_sources: HashSet<usize> = visible
                .clone()
                .map(|position| state.pages.entries[state.view[position]].source_index)
                .collect();
            state
                .visible_since
                .retain(|source, _| visible_sources.contains(source));
            let mut missing = Vec::new();
            let mut upgrades = Vec::new();
            let scale = window.window().scale_factor();
            let visible_range = visible.clone();

            let mut thumbnails = Vec::with_capacity(visible.len());
            let mut l2_promoted = 0usize;
            let mut l2_decode_dur = Duration::ZERO;
            for slot in visible {
                let entry = state.view[slot];
                let page = state.pages.entries[entry];
                let ratio = state.ratio_for_slot(entry);
                let grid = state.grid.as_ref().unwrap();
                let top = grid.top(slot);
                let row_paper_height = grid.row_paper_height(slot);
                let (paper_width, paper_height) = grid.paper_size(ratio);
                let edge = thumbnail_edge(paper_width, paper_height, scale, columns);
                let (ready, failed, image) = match state
                    .cache
                    .get_for_display_timed(page.source_index, page.rotation)
                {
                    None => {
                        state.visible_since.entry(page.source_index).or_insert(now);
                        missing.push((page.source_index, edge));
                        (false, false, Image::default())
                    }
                    Some((cached_edge, img, l2_dur)) => {
                        if let Some(dur) = l2_dur {
                            l2_promoted += 1;
                            l2_decode_dur += dur;
                        }
                        if cached_edge < edge {
                            upgrades.push((page.source_index, edge));
                        }
                        (true, img.is_none(), img.unwrap_or_default())
                    }
                };
                let show_source = if state.show_all_sources {
                    page.source_index != slot
                } else {
                    state.reordered.get(entry).copied().unwrap_or(false)
                };
                thumbnails.push(Thumbnail {
                    index: slot as i32,
                    source_page: (page.source_index + 1) as i32,
                    show_source,
                    rotation: page.rotation.degrees(),
                    top,
                    paper_width,
                    paper_height,
                    row_paper_height,
                    image,
                    ready,
                    failed,
                    selected: page.selected,
                    has_stamp: state.stamped_sources.contains(&page.source_index),
                });
            }
            // 已移除面板打开时，也尽力补齐列表中尚未缓存的小图（限制数量避免一次排太多任务）。
            if window.get_removed_visible() {
                for source in state.pages.removed_sources().into_iter().take(24) {
                    visible_sources.insert(source);
                    if state.cache.cached_edge(source).is_none() {
                        missing.push((source, 192));
                    }
                }
            }
            let all_visible_ready =
                !thumbnails.is_empty() && thumbnails.iter().all(|tile| tile.ready);
            if crate::perf::enabled()
                && all_visible_ready
                && thumbnails.iter().all(|tile| !tile.failed)
            {
                let mut times: Vec<_> = state
                    .thumbnail_samples
                    .iter()
                    .map(|s| s.render_ms)
                    .collect();
                times.sort_unstable();
                let median = times.get(times.len() / 2).copied();
                let sample_edge = thumbnails
                    .first()
                    .and_then(|t| state.cache.cached_edge((t.source_page - 1) as usize))
                    .unwrap_or(0);
                crate::perf::log_first_screen_if_needed(
                    state.revision,
                    thumbnails.len(),
                    sample_edge,
                    median,
                );
            }
            // 在完成本次可见页回升后再淘汰 L1（并降级至 L2 压缩缓存），确保可见页不被误逐。
            let (qoi_demoted, qoi_demote_dur) =
                state.cache.evict(&visible_sources, visible_range.len());

            // 连续大幅滚动（例如快速滚 PDF）切离旧视口时，重置批次，避免把多屏串联成「40/15」。
            if !missing.is_empty() {
                let disjoint = state.active_batch.as_ref().is_some_and(|batch| {
                    !batch.tracked_sources.is_empty()
                        && batch
                            .tracked_sources
                            .is_disjoint(&visible_sources)
                });
                if disjoint {
                    state.active_batch = None;
                }
            }
            if !missing.is_empty() && state.active_batch.is_none() {
                state.next_batch_id = state.next_batch_id.wrapping_add(1);
                let batch_id = state.next_batch_id;
                let (kind, started_at, debounce_ms) = match state.last_scroll_at.take() {
                    Some(scroll_at) => (
                        BatchKind::Scroll,
                        scroll_at,
                        if state.is_ofd || columns == 1 {
                            SCROLL_IDLE.as_millis() as u32
                        } else {
                            0
                        },
                    ),
                    None => (BatchKind::Viewport, now, 0),
                };
                state.active_batch = Some(ThumbBatch::new(batch_id, kind, started_at, debounce_ms));
            } else if !self.scroll_timer.running() && missing.is_empty() {
                state.last_scroll_at = None;
            }
            if let Some(batch) = state.active_batch.as_mut() {
                if batch.tracked_sources.is_empty() {
                    batch.tracked_sources = visible_sources.clone();
                } else {
                    batch.tracked_sources.extend(visible_sources.iter().copied());
                }
                batch.qoi_demoted += qoi_demoted;
                batch.qoi_demote_dur += qoi_demote_dur;
                batch.l2_promoted += l2_promoted;
                batch.l2_decode_dur += l2_decode_dur;
            }

            let mut wanted_sources = visible_sources;
            let mut prefetch = Vec::new();
            // 为前后页均分可见页之外的预算，避免大图在预取和淘汰之间循环。
            let neighbor_budget = if columns == 1 {
                let visible_bytes: usize = state.cache.hot.iter()
                    .filter(|entry| wanted_sources.contains(&entry.source_index))
                    .map(HotThumbnail::bytes)
                    .sum();
                L1_CACHE_BYTES.saturating_sub(visible_bytes) / 2
            } else {
                0
            };
            if !visible_range.is_empty() {
                let next_end = (visible_range.end + columns).min(total);
                let prev_start = if columns == 1 || cfg!(feature = "desktop") {
                    visible_range.start.saturating_sub(columns)
                } else {
                    visible_range.start
                };
                for slot in (visible_range.end..next_end).chain(prev_start..visible_range.start) {
                    let entry = state.view[slot];
                    let page = state.pages.entries[entry];
                    wanted_sources.insert(page.source_index);
                    if missing.is_empty() && upgrades.is_empty() {
                        let ratio = state.ratio_for_slot(entry);
                        let (paper_width, paper_height) =
                            state.grid.as_ref().unwrap().paper_size(ratio);
                        let edge = thumbnail_edge(paper_width, paper_height, scale, columns);
                        let edge = if columns == 1 {
                            let bytes_per_pixel = if cfg!(feature = "desktop") { 7 } else { 3 };
                            let max_edge = ((neighbor_budget / bytes_per_pixel) as f32).sqrt() as u32;
                            if max_edge < 192 {
                                continue;
                            }
                            edge.min(max_edge)
                        } else {
                            edge
                        };
                        let cached_edge = state.cache.cached_edge(page.source_index);
                        if cached_edge.is_none_or(|cached| cached < edge) {
                            prefetch.push((page.source_index, edge));
                        }
                    }
                }
            }
            self.viewport.update(state.revision, wanted_sources);

            let revision = state.revision;
            if !window.get_busy() && !self.scroll_timer.running() {
                let limit = thumbnails::worker_count();
                let active = state
                    .pending
                    .keys()
                    .filter(|(rev, _)| *rev == revision)
                    .count();
                let mut available = limit.saturating_sub(active);
                for (source_index, edge) in missing
                    .into_iter()
                    .chain(upgrades)
                    .chain(prefetch)
                {
                    if available == 0 {
                        break;
                    }
                    let key = (revision, source_index);
                    if let std::collections::btree_map::Entry::Vacant(slot) =
                        state.pending.entry(key)
                    {
                        let enqueued_at = Instant::now();
                        let dispatched = match self
                            .telemetry
                            .try_dispatch_direct(key.0, key.1, edge, enqueued_at)
                        {
                            Some(res) => res.is_ok(),
                            None => self
                                .worker
                                .send(Job::Thumbnail(key.0, key.1, edge, enqueued_at))
                                .is_ok(),
                        };
                        if !dispatched {
                            break;
                        }
                        slot.insert(ThumbnailRequest { edge, enqueued_at });
                        available -= 1;
                    }
                }
            }
            let pending_count = state
                .pending
                .keys()
                .filter(|(rev, _)| *rev == revision)
                .count();
            let outcome = RefreshOutcome {
                all_visible_ready,
                visible_count: thumbnails.len(),
                columns,
                window_width: win_size.width,
                window_height: win_size.height,
                scale,
                pending_count,
            };
            (
                thumbnails,
                content_height,
                scroll_target.map(|top| top.min(max_scroll)),
                outcome,
            )
        };
        if window.get_drag_page() != 0 && self.state.borrow().drag.is_none() {
            self.clear_drag_ui();
        }
        window.set_grid_content_height(content_height);
        if let Some(top) = scroll_target {
            window.invoke_scroll_thumbnail_grid(top);
        }
        self.update_tiles(thumbnails);
        outcome
    }

    fn update_tiles(&self, thumbnails: Vec<Thumbnail>) {
        let (Some(first), Some(old)) = (thumbnails.first(), self.tiles.row_data(0)) else {
            if !thumbnails.is_empty() || self.tiles.row_count() != 0 {
                self.tiles.set_vec(thumbnails);
            }
            return;
        };
        let new_start = first.index;
        let new_end = new_start + thumbnails.len() as i32;
        let old_end = old.index + self.tiles.row_count() as i32;
        if new_start >= old_end || old.index >= new_end {
            self.tiles.set_vec(thumbnails);
            return;
        }
        // 保留重叠行，滚过一行时只增删进入或离开视口的项目。
        for _ in 0..(new_start - old.index).max(0) {
            self.tiles.remove(0);
        }
        for _ in 0..(old_end - new_end).max(0) {
            self.tiles.remove(self.tiles.row_count() - 1);
        }
        for (row, tile) in thumbnails.into_iter().enumerate() {
            if tile.index < old.index || tile.index >= old_end {
                self.tiles.insert(row, tile);
            } else if self.tiles.row_data(row).as_ref() != Some(&tile) {
                self.tiles.set_row_data(row, tile);
            }
        }
    }
}

fn format_live_thumbnail_summary(samples: &VecDeque<ThumbSample>, edge: u32) -> Option<String> {
    if samples.is_empty() {
        return None;
    }
    let mut render_times: Vec<u32> = samples.iter().map(|s| s.render_ms.max(0) as u32).collect();
    let render_med = median_u32(&mut render_times)?;
    let render_min = *render_times.first().unwrap_or(&0);
    let render_max = *render_times.last().unwrap_or(&0);
    let mut visible_times: Vec<u32> = samples.iter().filter_map(|s| s.visible_ms).collect();
    let visible_part = if let Some(vis_med) = median_u32(&mut visible_times) {
        let vis_max = *visible_times.last().unwrap_or(&vis_med);
        format!("，「加载中…→完成」中位 {vis_med} ms（最大 {vis_max} ms）")
    } else {
        String::new()
    };
    let latest_edge = samples.back().map_or(edge, |s| s.edge);
    Some(format!(
        "最近 {} 张缩略图：单页渲染中位 {render_med} ms（{render_min}–{render_max} ms）{visible_part}，请求长边 {latest_edge} px",
        samples.len(),
    ))
}

fn format_thumb_batch(
    batch: &ThumbBatch,
    outcome: &RefreshOutcome,
    is_ofd: bool,
    ofd_stats: Option<ofdrw::RenderSessionStats>,
) -> String {
    let total = batch.records.len();
    let loaded_records: Vec<&TileRecord> = batch.records.iter().filter(|r| r.loaded).collect();
    let failed_count = total - loaded_records.len();
    let wall_ms = dur_ms_u32(batch.started_at.elapsed());
    let first_ms = batch.first_tile_ms.unwrap_or(wall_ms);
    let workers = thumbnails::worker_count();
    let edge = batch
        .records
        .last()
        .map_or(0, |r| r.requested_edge);
    let status_tag = if outcome.all_visible_ready {
        format!("完成 {}/{}", loaded_records.len(), outcome.visible_count)
    } else {
        format!("部分 {}/{}", loaded_records.len(), outcome.visible_count)
    };
    let failed_suffix = if failed_count > 0 {
        format!("，失败 {failed_count}")
    } else {
        String::new()
    };
    let debounce_suffix = if batch.scroll_debounce_ms > 0 {
        format!("，含滚动防抖 {} ms", batch.scroll_debounce_ms)
    } else {
        String::new()
    };

    let render_sum: Duration = loaded_records.iter().map(|r| r.render_dur()).sum();
    let engine_sum: Duration = loaded_records.iter().map(|r| r.engine_dur).sum();
    let rgb8_sum: Duration = loaded_records.iter().map(|r| r.rgb8_dur).sum();
    let parallelism = if wall_ms > 0 {
        dur_ms_f64(render_sum) / f64::from(wall_ms)
    } else {
        0.0
    };

    let mut ui_posts: Vec<u32> = batch.records.iter().map(|r| r.ui_post_ms).collect();
    let mut ui_applies: Vec<u32> = batch.records.iter().map(|r| r.ui_apply_ms).collect();
    let ui_post_med = median_u32(&mut ui_posts).unwrap_or(0);
    let ui_post_max = *ui_posts.last().unwrap_or(&0);
    let ui_apply_med = median_u32(&mut ui_applies).unwrap_or(0);
    let ui_apply_max = *ui_applies.last().unwrap_or(&0);

    let mut lines = Vec::new();
    lines.push(format!(
        "缩略图批次（{}，{}{failed_suffix}，{workers} 线程，{} 列，{}×{} @{:.2}x，长边 {edge} px{debounce_suffix}）：",
        batch.kind.label(),
        status_tag,
        outcome.columns,
        outcome.window_width,
        outcome.window_height,
        outcome.scale,
    ));
    lines.push(format!(
        "  首张 {first_ms} ms，全屏 {wall_ms} ms（并发效率 {parallelism:.2}x），回传UI中位 {ui_post_med} ms（最大 {ui_post_max} ms），刷新UI中位 {ui_apply_med} ms（最大 {ui_apply_max} ms），末帧绘制 测量中…"
    ));

    let mut vis_times: Vec<u32> = loaded_records.iter().filter_map(|r| r.visible_ms).collect();
    let mut wait_times: Vec<u32> = loaded_records
        .iter()
        .filter_map(|r| r.wait_dispatch_ms)
        .collect();
    let mut queue_times: Vec<u32> = loaded_records.iter().map(|r| r.queue_ms).collect();
    if let Some(vis_med) = median_u32(&mut vis_times) {
        let vis_max = *vis_times.last().unwrap_or(&vis_med);
        let wait_med = median_u32(&mut wait_times).unwrap_or(0);
        let queue_med = median_u32(&mut queue_times).unwrap_or(0);
        let queue_max = *queue_times.last().unwrap_or(&0);
        lines.push(format!(
            "  从「加载中…」到完成：中位 {vis_med} ms，最大 {vis_max} ms（槽位/防抖等待中位 {wait_med} ms，队列中位 {queue_med} ms / 最大 {queue_max} ms）"
        ));
    }

    let mut render_times: Vec<u32> = loaded_records.iter().map(|r| r.render_ms()).collect();
    if let Some(render_med) = median_u32(&mut render_times) {
        let render_min = *render_times.first().unwrap_or(&0);
        let render_max = *render_times.last().unwrap_or(&0);
        lines.push(format!(
            "  单页纯渲染：中位 {render_med} ms，最小 {render_min} ms，最大 {render_max} ms（累计 {:.0} ms，其中 rgb8 {:.0} ms）",
            dur_ms_f64(render_sum),
            dur_ms_f64(rgb8_sum),
        ));
    }

    if is_ofd {
        let mut t = ofdrw::RenderTimings::default();
        let mut counted_tiles = 0usize;
        for r in &loaded_records {
            if let Some(rt) = r.ofd_timings {
                counted_tiles += 1;
                t.hits += rt.hits;
                t.misses += rt.misses;
                t.bypasses += rt.bypasses;
                t.fast_image_hits += rt.fast_image_hits;
                t.svg_bytes = t.svg_bytes.saturating_add(rt.svg_bytes);
                t.svg_build += rt.svg_build;
                t.fontdb_clone += rt.fontdb_clone;
                t.embedded_fonts += rt.embedded_fonts;
                t.parse_tree += rt.parse_tree;
                t.rasterize += rt.rasterize;
            }
        }
        if counted_tiles > 0 {
            let sub_sum =
                t.svg_build + t.fontdb_clone + t.embedded_fonts + t.parse_tree + t.rasterize;
            let other_ms = (dur_ms_f64(engine_sum) - dur_ms_f64(sub_sum)).max(0.0);
            let svg_avg_kb = t
                .svg_bytes
                .checked_div(counted_tiles.saturating_sub(t.fast_image_hits).max(1))
                .unwrap_or(0) as f64
                / 1024.0;
            let fast_part = if t.fast_image_hits > 0 {
                format!("，快图直渲 {} 张", t.fast_image_hits)
            } else {
                String::new()
            };
            let stats_part = match ofd_stats {
                Some(stats) => {
                    let fallback_warn = if !loaded_records.is_empty() && stats.source_xml_parses == 0
                    {
                        " [⚠ 索引回退: source_xml_parses=0]"
                    } else {
                        ""
                    };
                    format!(
                        " | 解析 pages={} xml={} pageRes={}{fallback_warn}",
                        stats.pages_scans, stats.source_xml_parses, stats.page_res_parses
                    )
                }
                None => String::new(),
            };
            lines.push(format!(
                "  OFD 引擎阶段累计（{counted_tiles} 页）：svg生成 {:.0} ms（均 {svg_avg_kb:.1} KB），fontdb克隆 {:.0} ms，内嵌字体 {:.0} ms，SVG建树 {:.0} ms，栅格化 {:.0} ms，其它 {other_ms:.0} ms{fast_part} | 树缓存 hit={} miss={} bypass={}{stats_part}",
                dur_ms_f64(t.svg_build),
                dur_ms_f64(t.fontdb_clone),
                dur_ms_f64(t.embedded_fonts),
                dur_ms_f64(t.parse_tree),
                dur_ms_f64(t.rasterize),
                t.hits,
                t.misses,
                t.bypasses,
            ));
        }
    }

    if batch.qoi_demoted > 0 || batch.l2_promoted > 0 {
        lines.push(format!(
            "  缓存动作：L1→L2 QOI 压缩 {} 张（{:.1} ms），L2→L1 解码 {} 张（{:.1} ms）",
            batch.qoi_demoted,
            dur_ms_f64(batch.qoi_demote_dur),
            batch.l2_promoted,
            dur_ms_f64(batch.l2_decode_dur),
        ));
    }

    lines.push("  逐页明细（总=加载中→完成，等=槽位+防抖，排=队列，渲=引擎+rgb8，UI=回传+刷新）：".into());
    let mut selected_indices: Vec<usize> = if batch.records.len() <= 16 {
        (0..batch.records.len()).collect()
    } else {
        let mut idxs: Vec<usize> = (0..8).collect();
        let mut by_slow: Vec<usize> = (8..batch.records.len()).collect();
        by_slow.sort_by(|&a, &b| {
            batch.records[b]
                .render_dur()
                .cmp(&batch.records[a].render_dur())
        });
        idxs.extend(by_slow.into_iter().take(8));
        idxs.sort_unstable();
        idxs
    };
    selected_indices.dedup();
    for idx in selected_indices {
        let r = &batch.records[idx];
        let page_no = r.source_index + 1;
        if !r.loaded {
            lines.push(format!("  p{page_no}: 失败（排={}ms UI={}+{}ms）", r.queue_ms, r.ui_post_ms, r.ui_apply_ms));
            continue;
        }
        let total_str = r
            .visible_ms
            .map_or_else(|| "-".into(), |v| format!("{v}ms"));
        let wait_str = r
            .wait_dispatch_ms
            .map_or_else(|| "-".into(), |v| v.to_string());
        let eng_ms = dur_ms_u32(r.engine_dur);
        let rgb_ms = dur_ms_u32(r.rgb8_dur);
        lines.push(format!(
            "  p{page_no}: 总={total_str}(等={wait_str} 排={} 渲={eng_ms}+{rgb_ms} UI={}+{}) {}×{}@{:.0}dpi",
            r.queue_ms,
            r.ui_post_ms,
            r.ui_apply_ms,
            r.pixel_width,
            r.pixel_height,
            r.dpi,
        ));
    }
    if batch.records.len() > 16 {
        lines.push(format!("  （本批共 {} 张，已显示前 8 张与最慢 8 张）", batch.records.len()));
    }
    lines.join("\n")
}

/// 底栏导出摘要：让用户在点击导出前就知道会得到哪些页。
fn export_summary(scope: ExportScope, pages: &[ExportPage]) -> String {
    const MAX_LIST_CHARS: usize = 36;
    let rotated = pages
        .iter()
        .filter(|page| page.rotation != Rotation::Deg0)
        .count();
    let rotated = if rotated > 0 {
        format!("，含 {rotated} 页旋转")
    } else {
        String::new()
    };
    match scope {
        ExportScope::Nothing => "勾选页面，或旋转/移除/调序后即可导出".into(),
        ExportScope::Remaining => format!("将导出整理后的全部 {} 页{rotated}", pages.len()),
        ExportScope::Selected => {
            let numbers: Vec<u32> = pages.iter().map(|page| page.source_page).collect();
            let mut list = format_ranges(&numbers, "、", "–");
            if list.chars().count() > MAX_LIST_CHARS {
                list = list.chars().take(MAX_LIST_CHARS).collect::<String>() + "…";
            }
            format!("将导出所选 {} 页（原页 {list}）{rotated}", pages.len())
        }
    }
}

// 每 16ms 的逻辑像素位移，靠边时平滑加速。
fn edge_scroll_step(y: f32, height: f32) -> f32 {
    let band = 56.0_f32.min(height / 2.0);
    if band <= 0.0 || !(0.0..height).contains(&y) {
        return 0.0;
    }
    let strength = (1.0 - y.min(height - y) / band).max(0.0);
    (y - height / 2.0).signum() * strength * strength * 18.0
}

// Slint winit 一行滚轮为 60 个逻辑像素，触控板使用连续增量。
fn zoom_step(old: f32, delta: f32) -> f32 {
    (old * 1.15_f32.powf(delta / 60.0)).clamp(1.0, 4.0)
}

fn thumbnail_edge(width: f32, height: f32, scale: f32, columns: usize) -> u32 {
    let logical_max = width.max(height);
    if columns == 1 {
        let (_, limit) = PreviewMode::Detail.limits();
        return (logical_max * scale).ceil().clamp(1.0, limit as f32) as u32;
    }
    // 按卡片逻辑尺寸分级限制最大物理长边，避免高分屏 5 列网格把小卡片渲染到 1024px 浪费 3 倍像素与显存。
    let cap = if cfg!(feature = "desktop") {
        if logical_max <= 440.0 {
            576.0
        } else if logical_max <= 640.0 {
            768.0
        } else {
            896.0
        }
    } else if logical_max <= 440.0 {
        448.0
    } else if logical_max <= 640.0 {
        576.0
    } else {
        640.0
    };
    let pixels = (logical_max * scale).ceil().clamp(192.0, cap) as u32;
    pixels.div_ceil(64) * 64
}

#[cfg(test)]
mod tests {
    use super::*;
    use slint::platform::software_renderer::{MinimalSoftwareWindow, RepaintBufferType};
    use slint::platform::{
        update_timers_and_animations, Platform, PlatformError, PointerEventButton, WindowAdapter,
        WindowEvent,
    };
    use std::sync::mpsc::{channel, TryRecvError};

    fn test_window() -> (MainWindow, Rc<Cell<Duration>>) {
        struct TestPlatform(Rc<Cell<Duration>>);
        impl Platform for TestPlatform {
            fn create_window_adapter(&self) -> Result<Rc<dyn WindowAdapter>, PlatformError> {
                Ok(MinimalSoftwareWindow::new(RepaintBufferType::NewBuffer))
            }
            fn duration_since_start(&self) -> Duration {
                self.0.get()
            }
        }
        let clock = Rc::new(Cell::new(Duration::ZERO));
        let context = slint::platform::set_platform(Box::new(TestPlatform(clock.clone())));
        assert!(context.is_ok());
        let window = MainWindow::new().unwrap();
        window.show().unwrap();
        window
            .window()
            .set_size(slint::PhysicalSize::new(1100, 760));
        (window, clock)
    }

    #[test]
    fn thumbnail_cache_demotes_lru_to_warm_qoi_and_promotes_losslessly() {
        let mut cache = ThumbnailCache::default();
        let mut buf0 = SharedPixelBuffer::<Rgb8Pixel>::new(64, 96);
        buf0.make_mut_slice().fill(Rgb8Pixel::new(250, 250, 250));
        buf0.make_mut_slice()[123] = Rgb8Pixel::new(18, 42, 99);
        let img0 = Image::from_rgb8(buf0.clone());

        let mut buf1 = SharedPixelBuffer::<Rgb8Pixel>::new(64, 96);
        buf1.make_mut_slice().fill(Rgb8Pixel::new(240, 240, 240));
        let img1 = Image::from_rgb8(buf1);

        let mut buf2 = SharedPixelBuffer::<Rgb8Pixel>::new(64, 96);
        buf2.make_mut_slice().fill(Rgb8Pixel::new(230, 230, 230));
        let img2 = Image::from_rgb8(buf2);

        cache.insert(0, 320, img0, true);
        cache.insert(1, 320, img1, true);
        // 访问 page 0 使其成为 MRU，随后 page 1 应成为最先降级至 L2 的页。
        assert!(cache.get_for_display(0, Rotation::Deg0).is_some());
        cache.insert(2, 320, img2, true);

        let visible: HashSet<usize> = [2].into_iter().collect();
        cache.evict_with_limits(&visible, 2, usize::MAX, 16, 1024 * 1024);
        assert_eq!(cache.hot.len(), 2);
        assert_eq!(cache.warm.len(), 1);
        assert_eq!(cache.warm[0].source_index, 1);

        // 再次压缩 L1 到 1 张，page 0 也降级到 L2，随后回升并验证像素无损。
        cache.evict_with_limits(&visible, 1, usize::MAX, 16, 1024 * 1024);
        assert_eq!(cache.hot.len(), 1);
        assert_eq!(cache.warm.len(), 2);
        assert!(cache.warm_bytes < 64 * 96 * 3);

        let (edge, promoted) = cache.get_for_display(0, Rotation::Deg0).expect("promote from L2");
        assert_eq!(edge, 320);
        let restored = promoted.unwrap().to_rgb8().unwrap();
        assert_eq!(restored.as_slice(), buf0.as_slice());
    }

    #[test]
    fn cancelled_thumbnail_is_not_cached_as_failed() {
        let (window, _clock) = test_window();
        let (sender, requests) = channel();
        let browser = Browser::connect(&window, sender);
        window.invoke_document_opened(1, [std::f32::consts::SQRT_2; 2].into(), false);
        window.set_page_count(2);
        window.set_source_page_count(2);
        browser.refresh();
        assert!(matches!(requests.try_recv(), Ok(Job::Thumbnail(1, 0, _, _))));
        assert!(matches!(requests.try_recv(), Ok(Job::Thumbnail(1, 1, _, _))));

        // 收到被视口跳过取消的回调（loaded=false, elapsed=-1）：不应标记为渲染失败，且下次刷新可重新调度。
        window.invoke_thumbnail_ready(1, 0, Image::default(), false, -1);
        let tile0 = window.get_thumbnails().row_data(0).unwrap();
        assert!(!tile0.failed);
        assert!(!tile0.ready);
        assert!(matches!(requests.try_recv(), Ok(Job::Thumbnail(1, 0, _, _))));
    }

    #[test]
    fn independent_detail_uses_display_size_for_both_orientations_and_rendering() {
        let (main, _clock) = test_window();
        let (sender, jobs) = channel();
        let browser = Browser::connect(&main, sender);
        main.invoke_document_opened(1, [0.5].into(), false);
        main.set_page_count(1);
        browser.refresh();
        update_timers_and_animations();
        main.invoke_hover_thumbnail(0, true, 80.0, 180.0, ThumbnailBounds::default());
        let detail = DetailWindow::new().unwrap();
        detail.set_coverage(crate::screen_preview::COVERAGE as f32);
        detail.on_zoom_step(zoom_step);
        detail.show().unwrap();
        detail
            .window()
            .set_size(slint::PhysicalSize::new(1920, 1080));
        detail.set_preview_aspect(0.7);
        assert!((detail.get_fit_height() - 1036.8).abs() < 0.1);
        detail.set_preview_aspect(2.0);
        assert!((detail.get_fit_width() - 1843.2).abs() < 0.1);
        assert!((detail.get_fit_height() - 921.6).abs() < 0.1);
        browser.detail.set(browser.pointer_target.get());
        browser.detail_window.replace(Some(detail.clone_strong()));
        browser.render_detail();
        let (size, id) = jobs
            .try_iter()
            .find_map(|job| match job {
                Job::Preview(1, 0, size, id, _, PreviewMode::Detail) => Some((size, id)),
                _ => None,
            })
            .unwrap();
        assert_eq!(
            size,
            PreviewSize {
                width: 1844,
                height: 922
            }
        );
        let image = Image::from_rgb8(SharedPixelBuffer::new(160, 80));
        main.invoke_preview_ready(1, 0, id, image, "".into());
        assert_eq!(detail.get_preview_image().size().width, 160);
        detail
            .window()
            .dispatch_event(WindowEvent::PointerScrolled {
                position: slint::LogicalPosition::new(1500.0, 540.0),
                delta_x: 0.0,
                delta_y: 60.0,
            });
        assert!((detail.get_detail_zoom() - 1.15).abs() < 0.001);
        browser.close_detail();
        update_timers_and_animations();
        assert!(!detail.window().is_visible());
        assert_eq!(main.window().size(), slint::PhysicalSize::new(1100, 760));
    }

    #[test]
    fn middle_click_toggles_detail_without_selecting_or_reopening_on_release() {
        let (window, clock) = test_window();
        let (sender, jobs) = channel();
        let browser = Browser::connect(&window, sender);
        window.invoke_document_opened(1, [1.4; 10].into(), false);
        window.set_page_count(10);
        browser.refresh();
        update_timers_and_animations();
        let middle = |state| browser.detail_middle(state);
        assert!(!middle(ElementState::Pressed));
        assert!(!middle(ElementState::Released));
        let cursor = slint::LogicalPosition::new(80.0, 200.0);
        window
            .window()
            .dispatch_event(WindowEvent::PointerMoved { position: cursor });
        update_timers_and_animations();
        clock.set(HOVER_DELAY);
        update_timers_and_animations();
        let id = jobs
            .try_iter()
            .find_map(|job| match job {
                Job::Preview(_, 0, _, id, _, PreviewMode::Hover) => Some(id),
                _ => None,
            })
            .unwrap();
        let image = Image::from_rgb8(SharedPixelBuffer::new(200, 280));
        window.invoke_preview_ready(1, 0, id, image, "".into());
        assert!(window.get_preview_visible());
        assert!(middle(ElementState::Pressed));
        assert!(middle(ElementState::Released));
        assert!(window.get_detail_visible());
        assert!(!window.get_preview_visible());
        assert_eq!(window.get_preview_image().size().width, 200);
        assert!(middle(ElementState::Pressed));
        assert!(middle(ElementState::Released));
        assert!(!window.get_detail_visible());
        let space = |pressed| browser.detail_key(&Key::Named(NamedKey::Space), pressed, false);
        assert!(space(true) && space(false));
        assert!(middle(ElementState::Pressed) && middle(ElementState::Released));
        assert!(!window.get_detail_visible());
        assert!(middle(ElementState::Pressed) && middle(ElementState::Released));
        assert!(space(true) && space(false));
        assert!(!window.get_detail_visible());
        assert_eq!(window.get_selected_count(), 0);
        assert_eq!(window.get_grid_scroll_top(), 0.0);
    }

    #[test]
    fn detail_space_toggles_without_repeat_or_hover_rebound() {
        let (window, clock) = test_window();
        let (sender, jobs) = channel();
        let browser = Browser::connect(&window, sender);
        window.invoke_document_opened(1, [1.4; 20].into(), false);
        window.set_page_count(20);
        browser.refresh();
        update_timers_and_animations();
        let space =
            |pressed, repeat| browser.detail_key(&Key::Named(NamedKey::Space), pressed, repeat);
        assert!(!space(true, false));
        assert!(!space(true, true));
        let cursor = slint::LogicalPosition::new(80.0, 200.0);
        window
            .window()
            .dispatch_event(WindowEvent::PointerMoved { position: cursor });
        update_timers_and_animations();
        browser.dismiss_preview();
        update_timers_and_animations();
        let anchor = browser.pointer_target.get().unwrap();
        browser.modifiers.set(ModifiersState::CONTROL);
        assert!(!space(true, false));
        browser.modifiers.set(ModifiersState::empty());
        assert!(space(true, false));
        assert!(space(true, true));
        assert!(space(false, false));
        assert!(window.get_detail_visible());
        assert!(space(true, false));
        assert!(space(true, true));
        assert!(space(false, false));
        assert!(!window.get_detail_visible());
        assert!(space(true, false));
        assert!(space(false, false));
        assert!(window.get_detail_visible());
        browser.detail_cursor.set(Some((320.0, 200.0)));
        assert!(browser.detail_key(&Key::Named(NamedKey::Escape), true, false));
        assert!(!window.get_detail_visible());
        let other = Anchor {
            target: HoverTarget::Grid(1),
            source_index: 1,
            x: 320.0,
            ..anchor
        };
        browser.hover(other, true);
        clock.set(HOVER_DELAY * 2);
        update_timers_and_animations();
        assert!(browser.hovered.get().is_none());
        assert!(space(true, false));
        assert_eq!(window.get_detail_page(), 2);
        let first_id = jobs
            .try_iter()
            .find_map(|job| match job {
                Job::Preview(_, 0, _, id, _, PreviewMode::Detail) => Some(id),
                _ => None,
            })
            .unwrap();
        window.invoke_preview_ready(
            1,
            0,
            first_id,
            Image::from_rgb8(SharedPixelBuffer::new(20, 30)),
            "".into(),
        );
        assert_eq!(window.get_preview_image().size().width, 0);
        assert!(jobs
            .try_iter()
            .any(|job| matches!(job, Job::Preview(_, 1, _, _, _, PreviewMode::Detail))));
    }

    #[test]
    fn detail_locks_landscape_page_zooms_at_pointer_and_ignores_late_results() {
        let (window, clock) = test_window();
        let (sender, jobs) = channel();
        let browser = Browser::connect(&window, sender);
        window.invoke_document_opened(1, [0.5; 30].into(), false);
        window.set_page_count(30);
        browser.refresh();
        update_timers_and_animations();
        let point = slint::LogicalPosition::new;
        let move_to = |position| {
            window
                .window()
                .dispatch_event(WindowEvent::PointerMoved { position })
        };
        let wheel = |position, delta_y| {
            window
                .window()
                .dispatch_event(WindowEvent::PointerScrolled {
                    position,
                    delta_x: 0.0,
                    delta_y,
                })
        };
        let cursor = point(80.0, 180.0);
        move_to(cursor);
        update_timers_and_animations();
        assert!(browser.open_detail());
        assert!(window.get_detail_visible());
        assert!(window.get_fit_width() > 1050.0);
        let next_detail = || {
            jobs.try_iter().find_map(|job| match job {
                Job::Preview(1, 0, size, id, Rotation::Deg0, PreviewMode::Detail) => {
                    Some((size, id))
                }
                _ => None,
            })
        };
        let (size, id) = next_detail().unwrap();
        let image = || Image::from_rgb8(SharedPixelBuffer::new(160, 80));
        window.invoke_preview_ready(1, 0, id, image(), "".into());
        let focus = point(750.0, 480.0);
        wheel(focus, 60.0);
        update_timers_and_animations();
        assert!((window.get_detail_zoom() - 1.15).abs() < 0.001);
        assert!((window.get_pan_x() + 30.0).abs() < 0.01);
        assert!((window.get_pan_y() + 15.0).abs() < 0.01);
        wheel(focus, 2000.0);
        assert_eq!(window.get_detail_zoom(), 4.0);
        clock.set(Duration::from_millis(179));
        update_timers_and_animations();
        assert!(next_detail().is_none());
        clock.set(Duration::from_millis(181));
        update_timers_and_animations();
        let (large, late) = next_detail().unwrap();
        assert!(large.width > size.width);
        window.window().dispatch_event(WindowEvent::PointerPressed {
            position: focus,
            button: PointerEventButton::Left,
        });
        move_to(point(800.0, 500.0));
        window
            .window()
            .dispatch_event(WindowEvent::PointerReleased {
                position: point(800.0, 500.0),
                button: PointerEventButton::Left,
            });
        assert!((window.get_pan_x() + 550.0).abs() < 0.01);
        wheel(point(800.0, 500.0), -2000.0);
        assert_eq!(window.get_detail_zoom(), 1.0);
        assert_eq!((window.get_pan_x(), window.get_pan_y()), (0.0, 0.0));
        assert_eq!(window.get_grid_scroll_top(), 0.0);
        assert!(window.get_detail_visible());
        let outside = point(20.0, 40.0);
        move_to(outside);
        window.window().dispatch_event(WindowEvent::PointerPressed {
            position: outside,
            button: PointerEventButton::Left,
        });
        window
            .window()
            .dispatch_event(WindowEvent::PointerReleased {
                position: outside,
                button: PointerEventButton::Left,
            });
        assert!(!window.get_detail_visible());
        window.invoke_preview_ready(1, 0, late, image(), "".into());
        assert_eq!(window.get_preview_image().size().width, 0);
        assert!(!window.get_preview_visible());
    }

    #[test]
    fn viewport_prioritizes_visible_pages_and_hover_cancels_stale_previews() {
        let (window, clock) = test_window();
        let (sender, requests) = channel();
        let browser = Browser::connect(&window, sender);
        let limit = thumbnails::worker_count();
        let ratios = || [std::f32::consts::SQRT_2; 100].into();
        window.invoke_document_opened(1, ratios(), false);
        window.set_page_count(100);
        window.set_source_page_count(100);
        browser.refresh();
        for expected in 0..limit {
            assert!(
                matches!(requests.try_recv(), Ok(Job::Thumbnail(1, page, _, _)) if page == expected)
            );
        }
        assert!(matches!(requests.try_recv(), Err(TryRecvError::Empty)));
        assert!(window.get_thumbnails().row_count() <= 36);
        update_timers_and_animations();
        let cursor = slint::LogicalPosition::new(80.0, 200.0);
        window
            .window()
            .dispatch_event(WindowEvent::PointerMoved { position: cursor });
        update_timers_and_animations();
        assert!(!window.get_preview_visible());
        clock.set(HOVER_DELAY);
        update_timers_and_animations();
        assert!(!window.get_preview_visible());
        let Ok(Job::Preview(1, 0, size, hover_id, Rotation::Deg0, PreviewMode::Hover)) =
            requests.try_recv()
        else {
            panic!("悬停后应请求大图");
        };
        assert!(size.height > 600);
        assert!((window.get_anchor_x() - cursor.x).abs() < 1.0);
        let detail = Image::from_rgb8(slint::SharedPixelBuffer::new(80, 120));
        window.invoke_preview_ready(1, 0, hover_id.wrapping_sub(1), detail.clone(), "".into());
        assert!(!window.get_preview_visible());
        window.invoke_preview_ready(1, 0, hover_id, detail, "".into());
        assert!(window.get_preview_visible());
        assert_eq!(window.get_preview_image().size().height, 120);
        let paper = window.get_anchor_paper();
        assert!(window.get_preview_x() > paper.right);

        let moved = slint::LogicalPosition::new(paper.right - 6.0, cursor.y + 40.0);
        window
            .window()
            .dispatch_event(WindowEvent::PointerMoved { position: moved });
        window.window().dispatch_event(WindowEvent::PointerPressed {
            position: moved,
            button: PointerEventButton::Left,
        });
        window
            .window()
            .dispatch_event(WindowEvent::PointerReleased {
                position: moved,
                button: PointerEventButton::Left,
            });
        clock.set(HOVER_DELAY * 2);
        update_timers_and_animations();
        assert!(window.get_preview_visible());
        assert_eq!(window.get_selected_count(), 1);
        assert!((window.get_anchor_x() - cursor.x).abs() < 1.0);
        assert!(matches!(requests.try_recv(), Err(TryRecvError::Empty)));

        window.window().dispatch_event(WindowEvent::PointerMoved {
            position: slint::LogicalPosition::new(280.0, 200.0),
        });
        update_timers_and_animations();
        assert!(!window.get_preview_visible());
        clock.set(HOVER_DELAY * 3);
        update_timers_and_animations();
        assert!(!window.get_preview_visible());
        let Ok(Job::Preview(1, 1, _, hover_id, Rotation::Deg0, PreviewMode::Hover)) =
            requests.try_recv()
        else {
            panic!("换页后应请求新大图");
        };

        window
            .window()
            .dispatch_event(WindowEvent::PointerScrolled {
                position: slint::LogicalPosition::new(100.0, 200.0),
                delta_x: 0.0,
                delta_y: -3000.0,
            });
        update_timers_and_animations();
        assert!(!window.get_preview_visible());
        window.invoke_preview_ready(1, 1, hover_id, Image::default(), "迟到的预览".into());
        assert!(!window.get_preview_visible());
        let first_visible = window.get_thumbnails().row_data(0).unwrap().index as usize;
        assert!(first_visible > 0);
        assert!(matches!(requests.try_recv(), Err(TryRecvError::Empty)));
        window.invoke_thumbnail_ready(1, 0, Image::default(), true, 20);
        assert!(
            matches!(requests.try_recv(), Ok(Job::Thumbnail(1, index, _, _)) if index == first_visible)
        );

        window.invoke_document_opened(2, ratios(), false);
        window.invoke_reset_thumbnail_scroll();
        window.invoke_thumbnail_ready(1, first_visible as i32, Image::default(), true, 20);
        for expected in 0..limit {
            assert!(
                matches!(requests.try_recv(), Ok(Job::Thumbnail(2, page, _, _)) if page == expected)
            );
        }
        assert!(matches!(requests.try_recv(), Err(TryRecvError::Empty)));
        assert!(browser.state.borrow().cache.is_empty());

        let before = window.get_paper_width();
        window.set_requested_columns(3);
        update_timers_and_animations();
        let tile = window.get_thumbnails().row_data(0).unwrap();
        assert!(window.get_paper_width() > before * 1.5);
        assert!(
            (tile.paper_height - window.get_paper_width() * std::f32::consts::SQRT_2).abs() < 1.0
        );

        window.invoke_document_opened(3, ratios(), true);
        window.invoke_reset_thumbnail_scroll();
        browser.refresh();
        let initial_ofd = limit.min(window.get_thumbnails().row_count());
        for expected in 0..initial_ofd {
            assert!(
                matches!(requests.try_recv(), Ok(Job::Thumbnail(3, page, _, _)) if page == expected)
            );
        }
        assert!(matches!(requests.try_recv(), Err(TryRecvError::Empty)));
        window.invoke_thumbnail_ready(2, 0, Image::default(), true, 20);
        assert!(matches!(requests.try_recv(), Err(TryRecvError::Empty)));
        assert!(browser.state.borrow().cache.is_empty());

        window.invoke_scroll_thumbnail_grid(1000.0);
        update_timers_and_animations();
        window.invoke_thumbnail_ready(3, 0, Image::default(), true, 20);
        assert!(matches!(requests.try_recv(), Err(TryRecvError::Empty)));
        clock.set(clock.get() + SCROLL_IDLE);
        update_timers_and_animations();
        assert!(
            matches!(requests.try_recv(), Ok(Job::Thumbnail(3, index, _, _)) if index >= initial_ofd)
        );
        while let Ok(job) = requests.try_recv() {
            assert!(matches!(job, Job::Thumbnail(3, index, _, _) if index >= initial_ofd));
        }

        window.invoke_document_opened(4, ratios(), false);
        browser.refresh();
        assert!(matches!(requests.try_recv(), Ok(Job::Thumbnail(4, _, _, _))));
    }

    #[test]
    fn dismissing_an_unrendered_hover_discards_late_pixels() {
        let (window, clock) = test_window();
        let (sender, requests) = channel();
        let browser = Browser::connect(&window, sender);
        window.invoke_document_opened(1, [1.4].into(), false);
        window.set_page_count(1);
        window.set_source_page_count(1);
        browser.refresh();
        assert!(matches!(requests.try_recv(), Ok(Job::Thumbnail(1, 0, _, _))));
        update_timers_and_animations();

        window.invoke_hover_thumbnail(0, true, 80.0, 200.0, ThumbnailBounds::default());
        clock.set(HOVER_DELAY);
        update_timers_and_animations();
        let Ok(Job::Preview(1, 0, _, hover_id, Rotation::Deg0, PreviewMode::Hover)) =
            requests.try_recv()
        else {
            panic!("还没有缩略图时应在后台请求大图");
        };
        assert!(!window.get_preview_visible());
        browser.dismiss_preview();
        update_timers_and_animations();

        let image = Image::from_rgb8(slint::SharedPixelBuffer::new(80, 120));
        window.invoke_preview_ready(1, 0, hover_id, image, "".into());
        assert!(!window.get_preview_visible());
        window.invoke_hover_thumbnail(0, true, 80.0, 200.0, ThumbnailBounds::default());
        clock.set(HOVER_DELAY * 2);
        update_timers_and_animations();
        assert!(matches!(requests.try_recv(), Err(TryRecvError::Empty)));
    }

    #[test]
    fn grid_scroll_keeps_manual_zoom_separate_from_delayed_hover() {
        let (window, clock) = test_window();
        let (sender, _jobs) = channel();
        let browser = Browser::connect(&window, sender);
        window.invoke_document_opened(1, [1.4; 60].into(), false);
        window.set_page_count(60);
        browser.refresh();
        update_timers_and_animations();
        let position = slint::LogicalPosition::new(80.0, 220.0);
        browser.main_cursor.set(Some((position.x, position.y)));
        window.window().dispatch_event(WindowEvent::PointerMoved { position });
        update_timers_and_animations();
        let first = browser.pointer_target.get().unwrap();
        let bounds = window.invoke_grid_paper_bounds(window.get_thumbnails().row_data(0).unwrap());
        assert_eq!(first.paper, [bounds.left, bounds.top, bounds.right, bounds.bottom]);
        assert!(browser.hover_timer.running());
        let columns = window.get_grid_columns();
        let row = window.get_thumbnails().row_data(columns as usize).unwrap();
        window.invoke_scroll_thumbnail_grid(row.top);
        update_timers_and_animations();
        clock.set(HOVER_DELAY);
        update_timers_and_animations();
        assert!(browser.hovered.get().is_none());
        assert!(!window.get_preview_visible());
        assert!(browser.open_detail_from_space());
        assert_eq!(window.get_detail_page(), columns + 1);
        browser.close_detail();

        let next = slint::LogicalPosition::new(position.x + window.get_grid_column_width(), position.y);
        browser.main_cursor.set(Some((next.x, next.y)));
        window.window().dispatch_event(WindowEvent::PointerMoved { position: next });
        update_timers_and_animations();
        assert!(browser.hover_timer.running());
        assert!(!window.get_preview_visible());
        clock.set(HOVER_DELAY * 2);
        update_timers_and_animations();
        assert_eq!(browser.hovered.get().unwrap().source_index, columns as usize + 1);
        assert!(browser.state.borrow().preview_pending.is_some());
    }

    #[test]
    fn scrolling_in_one_row_reuses_tiles_and_reports_after_idle() {
        let (window, clock) = test_window();
        let (sender, _jobs) = channel();
        let browser = Browser::connect(&window, sender);
        window.invoke_document_opened(1, [1.5; 100].into(), false);
        window.set_page_count(100);
        browser.refresh();
        update_timers_and_animations();
        let first = window.get_thumbnails().row_data(0).unwrap();
        for pos in 1..=10 {
            window.invoke_scroll_thumbnail_grid(pos as f32);
            update_timers_and_animations();
        }
        assert_eq!(first, window.get_thumbnails().row_data(0).unwrap());
        clock.set(Duration::from_millis(200));
        update_timers_and_animations();
        let report = window.get_report();
        assert!(report.contains("跳过 10 次模型刷新"), "{report}");
        assert!(report.contains("原序"));
        window.invoke_scroll_thumbnail_grid(400.0);
        update_timers_and_animations();
        assert!(window.get_thumbnails().row_data(0).unwrap().index > 0);
    }

    #[test]
    fn landing_tracks_original_pages_and_yields_to_scroll_or_undo() {
        let (window, clock) = test_window();
        let (sender, _jobs) = channel();
        let browser = Browser::connect(&window, sender);
        window.invoke_document_opened(1, [1.4; 30].into(), false);
        window.set_page_count(30);
        window.set_source_page_count(30);
        for index in 0..30 {
            let mut buf = SharedPixelBuffer::<Rgb8Pixel>::new(150, 210);
            let color = if index == 0 {
                Rgb8Pixel::new(165, 207, 247)
            } else {
                Rgb8Pixel::new(255, 255, 255)
            };
            buf.make_mut_slice().fill(color);
            browser
                .state
                .borrow_mut()
                .cache
                .insert(index, 1400, Image::from_rgb8(buf), true);
        }
        browser.refresh();
        update_timers_and_animations();
        let x = window.get_grid_origin_x();
        let y = window.get_grid_origin_y();
        let width = window.get_grid_column_width();
        let frame = |ms| {
            clock.set(Duration::from_millis(ms));
            update_timers_and_animations();
            window.window().take_snapshot().unwrap()
        };
        window.invoke_drag_start(0, x + 3.8 * width, y + 145.0);
        frame(0);
        frame(160);
        browser.finish_drag(true);
        let landing = window.get_landing();
        assert!(landing.active);
        assert_eq!(landing.index, 3);
        assert_eq!(window.get_thumbnails().row_data(3).unwrap().source_page, 1);
        assert!((landing.motions.row_data(0).unwrap().dx - width).abs() < 0.1);
        let first = frame(161);
        let middle = frame(230);
        let last = frame(780);
        assert!(first.as_bytes() != middle.as_bytes());
        assert!(middle.as_bytes() != last.as_bytes());
        assert!(!window.get_landing().active);
        window.invoke_drag_start(3, x + 5.0, y + 100.0);
        browser.finish_drag(true);
        assert!(window.get_landing().active);
        window.invoke_scroll_thumbnail_grid(24.0);
        update_timers_and_animations();
        assert!(!window.get_landing().active);
        window.invoke_undo();
        assert_eq!(browser.state.borrow().pages.entries[3].source_index, 0);

        window.set_requested_columns(1);
        window.invoke_reset_thumbnail_scroll();
        update_timers_and_animations();
        window.invoke_drag_start(0, 500.0, y + 305.0);
        browser.scroll_drag(2.5 * window.get_grid_view_height());
        update_timers_and_animations();
        frame(800);
        frame(975);
        browser.finish_drag(true);
        assert!(window.get_landing().active);
        frame(1050);
        frame(1210);
        window.invoke_undo();
        assert!(!window.get_landing().active);
    }

    /// 固定窗口、同一滚动轨迹和热缓存。只测滚动回调，不包含 GPU 绘制与文档解码。
    #[test]
    #[ignore = "手动性能对比，使用 --ignored --nocapture"]
    fn scroll_hot_path_benchmark() {
        let (window, clock) = test_window();
        let (sender, _jobs) = channel();
        let browser = Browser::connect(&window, sender);
        let mut tick = Duration::ZERO;
        for (rev, pages) in [(1, 500), (2, 5000)] {
            let ratios: slint::ModelRc<f32> = Rc::new(VecModel::from(vec![1.4; pages])).into();
            window.invoke_document_opened(rev, ratios, false);
            window.set_page_count(pages as i32);
            let tile = Image::from_rgb8(SharedPixelBuffer::new(160, 224));
            for page in 0..30 {
                browser
                    .state
                    .borrow_mut()
                    .cache
                    .insert(page, 1024, tile.clone(), true);
            }
            browser.refresh();
            update_timers_and_animations();
            for stage in ["original", "cancel", "once", "repeated", "undo"] {
                let moves = match stage {
                    "cancel" | "once" => 1,
                    "repeated" => 7,
                    _ => 0,
                };
                for _ in 0..moves {
                    window.invoke_drag_start(
                        0,
                        window.get_grid_origin_x() + 4.8 * window.get_grid_column_width(),
                        window.get_grid_origin_y() + 100.0,
                    );
                    browser.finish_drag(stage != "cancel");
                }
                if stage == "undo" {
                    for _ in 0..8 {
                        window.invoke_undo();
                    }
                }
                assert_eq!(
                    browser.state.borrow().reordered.contains(&true),
                    matches!(stage, "once" | "repeated")
                );
                tick += Duration::from_secs(1);
                clock.set(tick);
                update_timers_and_animations();
                let mut times = Vec::new();
                for i in 0..420 {
                    tick += Duration::from_millis(8);
                    clock.set(tick);
                    let t = Instant::now();
                    window.invoke_scroll_thumbnail_grid(
                        (60 - (i % 120_i32 - 60).abs()) as f32 * 12.0,
                    );
                    update_timers_and_animations();
                    if i >= 60 {
                        times.push(t.elapsed().as_nanos());
                    }
                }
                times.sort_unstable();
                eprintln!(
                    "scroll pages={pages} {stage} median={}us p95={}us",
                    times[180] / 1000,
                    times[342] / 1000
                );
                window.invoke_scroll_thumbnail_grid(0.0);
                update_timers_and_animations();
            }
        }
    }

    #[test]
    fn drag_survives_source_recycling_and_tracks_a_stationary_cursor() {
        let (window, clock) = test_window();
        let (sender, _jobs) = channel();
        let browser = Browser::connect(&window, sender);
        window.invoke_document_opened(1, [1.4; 20].into(), false);
        window.set_page_count(20);
        window.set_requested_columns(1);
        update_timers_and_animations();
        let height = window.get_grid_view_height();
        let x = 550.0;
        let y = window.get_grid_origin_y() + height * 0.25;
        let pos = slint::LogicalPosition::new(x, y);
        window
            .window()
            .dispatch_event(WindowEvent::PointerMoved { position: pos });
        window.window().dispatch_event(WindowEvent::PointerPressed {
            position: pos,
            button: PointerEventButton::Left,
        });
        window.window().dispatch_event(WindowEvent::PointerMoved {
            position: slint::LogicalPosition::new(x + 20.0, y),
        });
        update_timers_and_animations();
        assert_eq!(window.get_drag_page(), 1);
        assert!(!window.get_gap().active);
        assert!(!browser.hover_timer.running());
        browser.scroll_drag(6.0 * height);
        update_timers_and_animations();
        assert_eq!(window.get_thumbnails().row_data(0).unwrap().index, 6);
        assert_eq!(window.get_gap().index, 6);
        assert!(window.get_gap().active);
        assert_eq!(window.get_drag_page(), 1);
        assert!(!window.get_can_undo());
        browser.drag_to(x, window.get_grid_origin_y() + height - 8.0);
        assert!(browser.edge_timer.running());
        clock.set(Duration::from_millis(20));
        update_timers_and_animations();
        assert!(window.get_grid_scroll_top() > height * 6.0);
        browser.drag_to(x, y);
        assert!(!browser.edge_timer.running());
        browser.finish_drag(true);
        window
            .window()
            .dispatch_event(WindowEvent::PointerReleased {
                position: pos,
                button: PointerEventButton::Left,
            });
        update_timers_and_animations();
        assert_eq!(window.get_selected_count(), 0);
        assert_eq!(browser.state.borrow().pages.entries[5].source_index, 0);
        assert_eq!(window.get_drag_page(), 0);
        assert!(!window.get_gap().active);
        assert!(window.get_can_undo());
        window.invoke_undo();
        assert_eq!(browser.state.borrow().pages.entries[0].source_index, 0);
        assert!(!window.get_can_undo());
        window.invoke_redo();
        assert_eq!(browser.state.borrow().pages.entries[5].source_index, 0);
    }

    #[test]
    fn wrap_guide_follows_row_and_cancel_or_outside_release_preserves_order() {
        let (window, _clock) = test_window();
        let (sender, _jobs) = channel();
        let browser = Browser::connect(&window, sender);
        window.invoke_document_opened(1, [1.4; 30].into(), false);
        window.set_page_count(30);
        browser.refresh();
        update_timers_and_animations();
        let x = window.get_grid_origin_x();
        let y = window.get_grid_origin_y();
        let cols = window.get_grid_columns();
        let second = window.get_thumbnails().row_data(cols as usize).unwrap().top;
        window.invoke_drag_start(0, x + window.get_grid_view_width() - 4.0, y + 80.0);
        let end = window.get_gap();
        assert_eq!((end.index, end.row), (cols, 0));
        browser.drag_to(x + 3.0, y + second + 20.0);
        let start = window.get_gap();
        assert_eq!((start.index, start.row), (cols, 1));
        browser.finish_drag(false);
        assert_eq!(window.get_drag_page(), 0);
        assert!(!window.get_gap().active);
        assert!(!window.get_can_undo());
        window.invoke_drag_start(1, x + window.get_grid_column_width(), y + 80.0);
        assert!(!window.get_gap().active);
        browser.finish_drag(true);
        assert!(!window.get_can_undo());
        window.invoke_drag_start(1, x + 1.0, y + 5.0);
        browser.drag_to(x - 1.0, y + 50.0);
        assert!(!window.get_gap().active);
        browser.finish_drag(true);
        assert!(!window.get_can_undo());
        assert!(!browser.edge_timer.running());
    }

    #[test]
    fn stationary_cursor_can_zoom_after_scrolling_across_pages() {
        let (window, clock) = test_window();
        let (sender, _jobs) = channel();
        let browser = Browser::connect(&window, sender);
        window.invoke_document_opened(1, [1.5; 12].into(), false);
        window.set_page_count(12);
        window.set_requested_columns(1);
        update_timers_and_animations();
        let position = slint::LogicalPosition::new(550.0, 250.0);
        window.window().dispatch_event(WindowEvent::PointerMoved { position });
        update_timers_and_animations();
        // 测试窗口只派发 Slint 事件，补上原生 CursorMoved 记录的窗口坐标。
        browser.main_cursor.set(Some((position.x, position.y)));
        let initial = browser.pointer_target.get().unwrap();
        let scroll = |delta_y| {
            window.window().dispatch_event(WindowEvent::PointerScrolled {
                position,
                delta_x: 0.0,
                delta_y,
            });
            update_timers_and_animations();
        };
        let space = |pressed| browser.detail_key(&Key::Named(NamedKey::Space), pressed, false);
        scroll(-30.0);
        assert!(space(true) && space(false));
        assert_eq!(window.get_detail_page(), 1);
        browser.close_detail();

        let height = window.get_grid_view_height();
        scroll(-height);
        clock.set(HOVER_DELAY);
        update_timers_and_animations();
        assert!(!browser.hover_timer.running());
        assert!(!window.get_preview_visible());
        assert!(browser.detail_middle(ElementState::Pressed));
        assert!(browser.detail_middle(ElementState::Released));
        assert_eq!(window.get_detail_page(), 2);
        browser.close_detail();

        // 页脚不属于纸面，不应沿用上一页的指针目标。
        window.invoke_scroll_thumbnail_grid(2.0 * height + initial.paper[1] - position.y - 12.0);
        update_timers_and_animations();
        assert!(!space(true));
    }

    #[test]
    fn single_column_fits_the_view_and_only_zooms_on_demand() {
        let (window, clock) = test_window();
        let (sender, _jobs) = channel();
        let browser = Browser::connect(&window, sender);
        window.invoke_document_opened(1, [1.5, 0.5, 1.5].into(), false);
        window.set_page_count(3);
        window.set_requested_columns(1);
        update_timers_and_animations();
        browser.refresh();
        let first = window.get_thumbnails().row_data(0).unwrap();
        assert_eq!(first.paper_height + 42.0, window.get_grid_view_height());
        assert!((first.paper_width * 1.5 - first.paper_height).abs() < 0.1);
        assert!(first.paper_width < window.get_paper_width());
        let pointer = |x| {
            window.window().dispatch_event(WindowEvent::PointerMoved {
                position: slint::LogicalPosition::new(x, 250.0),
            });
            update_timers_and_animations();
        };
        pointer(80.0);
        assert!(browser.pointer_target.get().is_none());
        pointer(550.0);
        assert!(browser.pointer_target.get().is_some());
        assert!(!browser.hover_timer.running());
        clock.set(HOVER_DELAY);
        update_timers_and_animations();
        assert!(!window.get_preview_visible());
        assert!(browser.open_detail_from_space());
        assert!(window.get_detail_visible());
        browser.close_detail();
        window.set_requested_columns(3);
        update_timers_and_animations();
        window.invoke_hover_thumbnail(0, true, 90.0, 220.0, ThumbnailBounds::default());
        assert!(browser.hover_timer.running());
    }

    #[test]
    fn single_column_upgrades_cached_pdf_after_scrolling_stops() {
        let (window, clock) = test_window();
        let (sender, jobs) = channel();
        let browser = Browser::connect(&window, sender);
        update_timers_and_animations();
        window.invoke_document_opened(1, [1.5].into(), false);
        window.set_page_count(1);
        browser.refresh();
        let Ok(Job::Thumbnail(1, 0, old_edge, _)) = jobs.try_recv() else {
            panic!("missing initial thumbnail");
        };
        let old = Image::from_rgb8(SharedPixelBuffer::new(64, 96));
        window.invoke_thumbnail_ready(1, 0, old, true, 10);
        window.set_requested_columns(1);
        update_timers_and_animations();
        let tile = window.get_thumbnails().row_data(0).unwrap();
        assert_eq!(tile.image.size().width, 64);
        assert!(matches!(jobs.try_recv(), Err(TryRecvError::Empty)));
        clock.set(SCROLL_IDLE);
        update_timers_and_animations();
        let Ok(Job::Thumbnail(1, 0, edge, _)) = jobs.try_recv() else {
            panic!("missing reading upgrade");
        };
        assert!(edge > old_edge);
        assert_eq!(edge, tile.paper_height.ceil() as u32);
    }

    #[test]
    fn single_column_uses_physical_pixels_without_the_thumbnail_cap() {
        assert_eq!(thumbnail_edge(600.0, 900.0, 2.0, 1), 1800);
        assert_eq!(thumbnail_edge(900.0, 600.0, 2.0, 1), 1800);
        assert!(thumbnail_edge(600.0, 900.0, 2.0, 2) <= 896);
        assert_eq!(
            thumbnail_edge(6000.0, 9000.0, 2.0, 1),
            PreviewMode::Detail.limits().1 as u32
        );
    }

    #[test]
    fn wider_columns_keep_the_old_image_and_request_more_pixels_after_settling() {
        let (window, clock) = test_window();
        let (sender, requests) = channel();
        let browser = Browser::connect(&window, sender);
        update_timers_and_animations();
        window.invoke_document_opened(1, [std::f32::consts::SQRT_2; 3].into(), true);
        window.set_page_count(3);
        window.set_source_page_count(3);
        browser.refresh();
        let old = Image::from_rgb8(slint::SharedPixelBuffer::new(64, 90));
        let mut old_edge = 0;
        for index in 0..3 {
            let Ok(Job::Thumbnail(1, page, edge, _)) = requests.try_recv() else {
                panic!("missing initial thumbnail")
            };
            assert_eq!(page, index);
            old_edge = edge;
            window.invoke_thumbnail_ready(1, index as i32, old.clone(), true, 20);
        }

        window.set_requested_columns(3);
        update_timers_and_animations();
        assert_eq!(
            window
                .get_thumbnails()
                .row_data(0)
                .unwrap()
                .image
                .size()
                .width,
            64
        );
        assert!(matches!(requests.try_recv(), Err(TryRecvError::Empty)));
        clock.set(SCROLL_IDLE);
        update_timers_and_animations();
        assert!(matches!(requests.try_recv(), Ok(Job::Thumbnail(1, 0, edge, _)) if edge > old_edge));
        let sharper = Image::from_rgb8(slint::SharedPixelBuffer::new(320, 450));
        window.invoke_thumbnail_ready(1, 0, sharper, true, 30);
        assert_eq!(
            window
                .get_thumbnails()
                .row_data(0)
                .unwrap()
                .image
                .size()
                .width,
            320
        );
    }

    #[test]
    fn rotating_and_reordering_reuses_cached_thumbnails_without_rerendering() {
        let (window, _clock) = test_window();
        let (sender, requests) = channel();
        let browser = Browser::connect(&window, sender);
        update_timers_and_animations();
        window.invoke_document_opened(1, [1.5, 1.5, 1.5].into(), false);
        window.set_page_count(3);
        window.set_source_page_count(3);
        browser.refresh();

        let portrait = Image::from_rgb8(slint::SharedPixelBuffer::new(200, 300));
        for index in 0..3 {
            assert!(matches!(requests.try_recv(), Ok(Job::Thumbnail(1, page, _, _)) if page == index));
            window.invoke_thumbnail_ready(1, index as i32, portrait.clone(), true, 10);
        }
        assert!(matches!(requests.try_recv(), Err(TryRecvError::Empty)));

        // Rotate slot 0 clockwise: cached portrait 200x300 rotates in-memory to 300x200 without re-requesting render.
        // Slot 0 becomes shorter than portrait slot 1 in the same row, so both share row_paper_height for bottom alignment.
        window.invoke_rotate_page(0, true);
        let tile0 = window.get_thumbnails().row_data(0).unwrap();
        let tile1 = window.get_thumbnails().row_data(1).unwrap();
        assert_eq!(tile0.rotation, 90);
        assert_eq!(tile0.image.size().width, 300);
        assert_eq!(tile0.image.size().height, 200);
        assert!(tile0.paper_height < tile1.paper_height);
        assert!((tile0.row_paper_height - tile1.row_paper_height).abs() < 0.5);
        assert!((tile0.row_paper_height - tile1.paper_height).abs() < 0.5);
        assert!(window.get_can_undo());
        assert!(window.get_pages_modified());
        assert!(matches!(requests.try_recv(), Err(TryRecvError::Empty)));

        // Drag slot 2 before slot 0.
        let origin_x = window.get_grid_origin_x();
        let origin_y = window.get_grid_origin_y();
        window.invoke_drag_start(2, origin_x + 10.0, origin_y + 20.0);
        browser.finish_drag(true);
        assert_eq!(window.get_thumbnails().row_data(0).unwrap().source_page, 3);
        assert_eq!(window.get_thumbnails().row_data(1).unwrap().source_page, 1);
        assert_eq!(window.get_thumbnails().row_data(1).unwrap().rotation, 90);
        assert!(matches!(requests.try_recv(), Err(TryRecvError::Empty)));

        // Undo brings slot 0 back to source page 1 rotated 90 deg.
        window.invoke_undo();
        assert_eq!(window.get_thumbnails().row_data(0).unwrap().source_page, 1);
        assert_eq!(window.get_thumbnails().row_data(0).unwrap().rotation, 90);
        assert!(window.get_can_redo());

        // Single-page remove deletes slot 1 and can be undone.
        window.invoke_remove_page(1);
        assert_eq!(window.get_page_count(), 2);
        assert_eq!(window.get_thumbnails().row_data(1).unwrap().source_page, 3);
        window.invoke_undo();
        assert_eq!(window.get_page_count(), 3);
        assert_eq!(window.get_thumbnails().row_data(1).unwrap().source_page, 2);
    }

    #[test]
    fn export_only_view_maps_actions_and_removed_pages_can_be_restored() {
        let (window, _clock) = test_window();
        let (sender, _requests) = channel();
        let browser = Browser::connect(&window, sender);
        update_timers_and_animations();
        window.invoke_document_opened(1, [1.5; 5].into(), false);
        window.set_source_page_count(5);
        browser.refresh();
        assert_eq!(window.get_export_count(), 0);

        // 勾选原第 2、4 页后只看导出页：网格只剩两张，按导出顺序排列。
        window.invoke_toggle_page(1);
        window.invoke_toggle_page(3);
        assert_eq!(window.get_export_count(), 2);
        assert!(window.get_export_summary().contains("2、4"));
        window.invoke_set_export_only(true);
        assert!(window.get_export_only());
        let tiles = window.get_thumbnails();
        assert_eq!(tiles.row_count(), 2);
        assert_eq!(tiles.row_data(1).unwrap().source_page, 4);

        // 筛选视图的页间位置仍映射到完整页序，撤销后筛选不变。
        window.invoke_drag_start(
            1,
            window.get_grid_origin_x() + 10.0,
            window.get_grid_origin_y() + 80.0,
        );
        browser.finish_drag(true);
        assert_eq!(tiles.row_data(0).unwrap().source_page, 4);
        assert_eq!(tiles.row_data(1).unwrap().source_page, 2);
        window.invoke_undo();
        assert_eq!(tiles.row_data(1).unwrap().source_page, 4);

        // 在筛选视图里旋转第 2 张，作用到原第 4 页。
        window.invoke_rotate_page(1, true);
        assert_eq!(window.get_thumbnails().row_data(1).unwrap().rotation, 90);
        assert!(window.get_export_summary().contains("1 页旋转"));

        window.invoke_hover_thumbnail(1, true, 320.0, 200.0, ThumbnailBounds::default());
        assert!(browser.open_detail());
        assert_eq!(window.get_detail_page(), 2);
        assert_eq!(browser.detail.get().unwrap().source_index, 3);
        assert!((window.get_preview_aspect() - 1.5).abs() < 0.001);
        browser.close_detail();
        assert_eq!(window.get_selected_count(), 2);

        // 取消全部勾选后无可导出的所选页，筛选回落为整理后的全部页。
        window.invoke_select_all(false);
        assert_eq!(window.get_export_count(), 5);
        assert_eq!(window.get_thumbnails().row_count(), 5);
        window.invoke_undo();
        assert_eq!(window.get_selected_count(), 2);

        // 移除后可从列表单独恢复，不影响旋转。
        window.invoke_set_export_only(false);
        window.invoke_remove_page(0);
        window.invoke_open_removed();
        assert!(window.get_removed_visible());
        assert_eq!(window.get_removed_pages().row_data(0).unwrap().source_page, 1);
        window.invoke_restore_page(1);
        assert_eq!(window.get_page_count(), 5);
        assert!(!window.get_removed_visible());
        assert_eq!(window.get_thumbnails().row_data(0).unwrap().source_page, 1);
        assert_eq!(window.get_thumbnails().row_data(3).unwrap().rotation, 90);
    }

    #[test]
    fn removed_pages_hover_preview_and_show_source_flags() {
        let (window, clock) = test_window();
        let (sender, requests) = channel();
        let browser = Browser::connect(&window, sender);
        update_timers_and_animations();
        window.invoke_document_opened(1, [1.5; 4].into(), false);
        window.set_source_page_count(4);
        browser.refresh();

        // 排空初始缩略图请求。
        while requests.try_recv().is_ok() {}

        // 移除第 1 页后，后续页不应标记为已调序（show_source 均为 false）。
        window.invoke_remove_page(0);
        let tiles = window.get_thumbnails();
        assert_eq!(tiles.row_count(), 3);
        for row in 0..3 {
            assert!(!tiles.row_data(row).unwrap().show_source);
        }

        // 打开已移除列表并悬停在原第 1 页的小图上，应复用大图预览链路。
        window.invoke_open_removed();
        update_timers_and_animations();
        assert!(window.get_removed_visible());
        while requests.try_recv().is_ok() {}
        window.invoke_hover_removed(
            1,
            true,
            820.0,
            120.0,
            ThumbnailBounds {
                left: 788.0,
                top: 90.0,
                right: 1088.0,
                bottom: 174.0,
            },
        );
        clock.set(clock.get() + HOVER_DELAY + Duration::from_millis(10));
        update_timers_and_animations();

        let hover_id = match requests.try_recv() {
            Ok(Job::Preview(1, 0, _, hover_id, Rotation::Deg0, PreviewMode::Hover)) => hover_id,
            _ => panic!("expected preview job for removed source page 0"),
        };
        let image = Image::from_rgb8(slint::SharedPixelBuffer::new(400, 600));
        window.invoke_preview_ready(1, 0, hover_id, image, "".into());
        assert!(window.get_preview_visible());

        // 从已移除面板的普通悬停直接进入精确预览，复用首帧且不关闭面板。
        assert!(browser.open_detail());
        assert!(!window.get_preview_visible());
        assert_eq!(window.get_preview_image().size().width, 400);
        assert_eq!(window.get_detail_page(), 1);
        browser.close_detail();
        assert!(window.get_removed_visible());
        window.invoke_hover_removed(
            1,
            false,
            820.0,
            120.0,
            ThumbnailBounds {
                left: 788.0,
                top: 90.0,
                right: 1088.0,
                bottom: 174.0,
            },
        );
        assert!(!window.get_preview_visible());
    }

    #[test]
    fn first_screen_thumbnail_batch_logs_detailed_diagnostics_and_patches_paint_time() {
        let (window, _clock) = test_window();
        let (sender, requests) = channel();
        let telemetry = Arc::new(ThumbTelemetry::default());
        let diagnostics = Arc::new(Mutex::new(DiagnosticLog::default()));
        let browser = Browser::connect_with_viewport(
            &window,
            sender,
            Arc::default(),
            Arc::clone(&telemetry),
            Arc::clone(&diagnostics),
        );
        window.invoke_document_opened(1, [std::f32::consts::SQRT_2; 2].into(), true);
        window.set_page_count(2);
        window.set_source_page_count(2);
        browser.refresh();

        let img = Image::from_rgb8(SharedPixelBuffer::new(318, 448));
        for index in 0..2 {
            let Ok(Job::Thumbnail(1, page, _edge, enqueued_at)) = requests.try_recv() else {
                panic!("expected thumbnail job for page {index}");
            };
            assert_eq!(page, index);
            telemetry.record_tile_timing(thumbnails::TileTiming {
                revision: 1,
                source_index: index,
                dpi: 54.0,
                pixel_width: 318,
                pixel_height: 448,
                enqueued_at,
                worker_start_at: enqueued_at,
                worker_done_at: Instant::now(),
                engine_dur: Duration::from_millis(120 + index as u64 * 30),
                rgb8_dur: Duration::from_millis(2),
                ofd_timings: None,
            });
            window.invoke_thumbnail_ready(1, index as i32, img.clone(), true, 122 + index as i32 * 30);
        }

        let report_before_paint = window.get_report();
        assert!(report_before_paint.contains("缩略图批次（首屏，完成 2/2"));
        assert!(report_before_paint.contains("从「加载中…」到完成"));
        assert!(report_before_paint.contains("p1:"));
        assert!(report_before_paint.contains("p2:"));
        assert!(report_before_paint.contains("318×448@54dpi"));
        assert!(window.get_thumbnail_report().contains("单页渲染中位"));

        update_timers_and_animations();
        let report_after_paint = window.get_report();
        assert!(report_after_paint.contains("末帧绘制 "));
        assert!(!report_after_paint.contains("末帧绘制 测量中…"));
    }

    #[test]
    fn unsaved_guard_blocks_close_and_open_when_dirty_and_resumes_after_discard_or_export() {
        let (window, _clock) = test_window();
        let (sender, requests) = channel();
        let browser = Browser::connect(&window, sender);
        let picker_calls = Rc::new(Cell::new(0));
        let picker_counter = Rc::clone(&picker_calls);
        browser.set_open_picker(move |_| {
            picker_counter.set(picker_counter.get() + 1);
        });

        let export_calls = Rc::new(Cell::new(0));
        let export_counter = Rc::clone(&export_calls);
        window.on_export_selection(move |_as_ofd| {
            export_counter.set(export_counter.get() + 1);
        });

        window.invoke_document_opened(1, [1.5; 3].into(), false);
        window.set_source_page_count(3);
        browser.refresh();
        while requests.try_recv().is_ok() {}

        // 未修改时直接放行打开文件、路径打开和关闭。
        browser.request_open_picker();
        assert_eq!(picker_calls.get(), 1);
        assert!(!window.get_unsaved_confirm_visible());

        browser.request_open_path(PathBuf::from("clean.pdf"));
        assert!(matches!(
            requests.try_recv(),
            Ok(Job::Open(path)) if path == std::path::Path::new("clean.pdf")
        ));
        window.set_busy(false);
        assert!(!window.get_unsaved_confirm_visible());
        assert_eq!(
            browser.handle_close_requested(),
            slint::CloseRequestResponse::HideWindow
        );

        // 旋转后变脏：关闭请求被拦截并弹出确认框，且详情预览被阻止。
        window.invoke_rotate_page(0, true);
        assert!(browser.has_unsaved_edits());
        assert_eq!(
            browser.handle_close_requested(),
            slint::CloseRequestResponse::KeepWindowShown
        );
        assert!(window.get_unsaved_confirm_visible());
        assert_eq!(*browser.pending_action.borrow(), Some(PendingAction::Close));
        window.invoke_hover_thumbnail(0, true, 120.0, 120.0, ThumbnailBounds::default());
        assert!(!browser.open_detail());

        // 取消弹窗清空待执行动作。
        window.invoke_cancel_unsaved_confirm();
        assert!(!window.get_unsaved_confirm_visible());
        assert!(browser.pending_action.borrow().is_none());

        // 拖入/打开路径时拦截，点击「放弃修改」后提交 Job::Open。
        browser.request_open_path(PathBuf::from("next.pdf"));
        assert!(window.get_unsaved_confirm_visible());
        assert!(matches!(requests.try_recv(), Err(TryRecvError::Empty)));
        window.invoke_confirm_discard_unsaved();
        assert!(!window.get_unsaved_confirm_visible());
        assert!(matches!(
            requests.try_recv(),
            Ok(Job::Open(path)) if path == std::path::Path::new("next.pdf")
        ));
        window.set_busy(false);

        // 再次请求打开文件选择器，点击「导出」：若仅导出部分勾选页，仍保持脏状态且不继续打开。
        window.invoke_toggle_page(0);
        browser.request_open_picker();
        assert!(window.get_unsaved_confirm_visible());
        window.invoke_confirm_export_unsaved();
        assert!(!window.get_unsaved_confirm_visible());
        assert_eq!(export_calls.get(), 1);
        let partial = browser.export_pages(&window).unwrap();
        assert_eq!(partial.len(), 1);
        browser.finish_export(1, true, &partial);
        assert!(browser.has_unsaved_edits());
        assert_eq!(picker_calls.get(), 1);

        // 导出失败或取消保存/OFD 确认时清空待执行动作，不继续打开。
        window.invoke_select_all(false);
        browser.request_open_picker();
        window.invoke_confirm_export_unsaved();
        assert_eq!(export_calls.get(), 2);
        browser.finish_export(1, false, &[]);
        assert!(browser.has_unsaved_edits());
        assert_eq!(picker_calls.get(), 1);

        browser.request_open_picker();
        window.invoke_confirm_export_unsaved();
        assert_eq!(export_calls.get(), 3);
        browser.cancel_pending_export();
        assert!(browser.pending_action.borrow().is_none());
        assert!(!browser.exporting_for_pending.get());
        assert_eq!(picker_calls.get(), 1);

        // 全量导出成功后清除脏状态并恢复待执行动作（打开选择器），后续关闭不再弹窗。
        browser.request_open_picker();
        window.invoke_confirm_export_unsaved();
        assert_eq!(export_calls.get(), 4);
        let full = browser.export_pages(&window).unwrap();
        assert_eq!(full.len(), 3);
        browser.finish_export(1, true, &full);
        assert!(!browser.has_unsaved_edits());
        assert_eq!(picker_calls.get(), 2);
        assert_eq!(
            browser.handle_close_requested(),
            slint::CloseRequestResponse::HideWindow
        );

        // 再次修改后弹出确认框，打开新文档时自动重置弹窗状态与脏标记。
        window.invoke_rotate_page(1, true);
        assert_eq!(
            browser.handle_close_requested(),
            slint::CloseRequestResponse::KeepWindowShown
        );
        assert!(window.get_unsaved_confirm_visible());
        window.invoke_document_opened(2, [1.5; 2].into(), false);
        assert!(!window.get_unsaved_confirm_visible());
        assert!(!browser.has_unsaved_edits());
        assert!(browser.pending_action.borrow().is_none());

        // 脏状态下点击关闭并选择「放弃修改」，force_close 置位且关闭不再拦截。
        window.invoke_rotate_page(0, true);
        assert_eq!(
            browser.handle_close_requested(),
            slint::CloseRequestResponse::KeepWindowShown
        );
        window.invoke_confirm_discard_unsaved();
        assert!(!window.get_unsaved_confirm_visible());
        assert!(browser.force_close.get());
        assert_eq!(
            browser.handle_close_requested(),
            slint::CloseRequestResponse::HideWindow
        );
    }
}
