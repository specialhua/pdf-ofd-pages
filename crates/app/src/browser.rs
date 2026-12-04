//! 缩略图优先请求可见页，按文档版本丢弃旧的结果。

use crate::{document::PreviewSize, grid::Grid, pages::PageList, thumbnails};
use crate::{screen_preview::Screen, Job, MainWindow, ScreenPreview, Thumbnail, ThumbnailBounds};
use slint::winit_030::{
    winit::{
        event::{ElementState, WindowEvent},
        keyboard::{Key, NamedKey},
    },
    EventResult, WinitWindowAccessor,
};
use slint::{ComponentHandle, Image, Model, Timer, TimerMode, VecModel, Weak};
use std::cell::{Cell, RefCell};
use std::collections::{BTreeMap, BTreeSet, VecDeque};
use std::rc::Rc;
use std::sync::mpsc::Sender;
use std::time::Duration;

#[cfg(feature = "desktop")]
const CACHE_PAGES: usize = 128;
#[cfg(not(feature = "desktop"))]
const CACHE_PAGES: usize = 48;
#[cfg(feature = "desktop")]
const CACHE_BYTES: usize = 192 * 1024 * 1024;
#[cfg(not(feature = "desktop"))]
const CACHE_BYTES: usize = 48 * 1024 * 1024;
#[cfg(feature = "desktop")]
const SCROLL_IDLE: Duration = Duration::from_millis(70);
#[cfg(not(feature = "desktop"))]
const SCROLL_IDLE: Duration = Duration::from_millis(180);
const HOVER_DELAY: Duration = Duration::from_millis(500);

struct CachedThumbnail {
    index: usize,
    edge: u32,
    image: Option<Image>,
}

impl CachedThumbnail {
    fn bytes(&self) -> usize {
        self.image.as_ref().map_or(0, |image| {
            let size = image.size();
            size.width as usize * size.height as usize * 3
        })
    }
}

#[derive(Clone, Copy)]
struct ThumbnailRequest {
    edge: u32,
}

#[derive(Clone, Copy)]
struct Anchor {
    index: usize,
    x: f32,
    y: f32,
    paper: [f32; 4],
}

#[derive(Default)]
struct State {
    revision: i32,
    pages: PageList,
    cache: VecDeque<CachedThumbnail>,
    pending: BTreeMap<(i32, usize), ThumbnailRequest>,
    preview_pending: Option<i32>,
    ratios: Vec<f32>,
    grid: Option<Grid>,
    is_ofd: bool,
    thumbnail_times: VecDeque<i32>,
}

pub struct Browser {
    window: Weak<MainWindow>,
    worker: Sender<Job>,
    state: RefCell<State>,
    tiles: Rc<VecModel<Thumbnail>>,
    hovered: Cell<Option<Anchor>>,
    blocked_hover: Cell<Option<(usize, bool)>>,
    preview_id: Cell<i32>,
    screen_preview: RefCell<Option<ScreenPreview>>,
    preview_screen: RefCell<Option<Screen>>,
    preview_needed: Cell<Option<(usize, PreviewSize)>>,
    dismiss_timer: Timer,
    hover_timer: Timer,
    scroll_timer: Timer,
}

impl Browser {
    pub fn connect(window: &MainWindow, worker: Sender<Job>) -> Rc<Self> {
        let tiles = Rc::new(VecModel::default());
        window.set_thumbnails(tiles.clone().into());
        let browser = Rc::new(Self {
            window: window.as_weak(),
            worker,
            state: RefCell::default(),
            tiles,
            hovered: Cell::default(),
            blocked_hover: Cell::default(),
            preview_id: Cell::default(),
            screen_preview: RefCell::default(),
            preview_screen: RefCell::default(),
            preview_needed: Cell::default(),
            dismiss_timer: Timer::default(),
            hover_timer: Timer::default(),
            scroll_timer: Timer::default(),
        });

        let view = Rc::clone(&browser);
        window.on_document_opened(move |revision, ratios, is_ofd| {
            view.cancel_preview();
            view.blocked_hover.set(None);
            view.scroll_timer.stop();
            let mut state = view.state.borrow_mut();
            state.revision = revision;
            state.pages = PageList::new(ratios.row_count());
            state.ratios = ratios.iter().collect();
            state.grid = None;
            state.is_ofd = is_ofd;
            state.cache.clear();
            state.thumbnail_times.clear();
            if let Some(window) = view.window.upgrade() {
                window.set_thumbnail_report("".into());
            }
        });
        let view = Rc::clone(&browser);
        window.on_thumbnail_window_changed(move || view.refresh());
        let view = Rc::clone(&browser);
        window.on_grid_moved(move || view.grid_moved());
        let view = Rc::clone(&browser);
        window.on_hover_thumbnail(move |index, inside, x, y, paper| {
            let anchor = Anchor {
                index: index as usize,
                x,
                y,
                paper: [paper.left, paper.top, paper.right, paper.bottom],
            };
            view.hover(anchor, inside);
        });
        let view = Rc::clone(&browser);
        window.on_cancel_preview(move || view.cancel_preview());
        let view = Rc::downgrade(&browser);
        window.window().on_winit_window_event(move |_, event| {
            let Some(view) = view.upgrade() else {
                return EventResult::Propagate;
            };
            if view.hovered.get().is_none() {
                return EventResult::Propagate;
            }
            match event {
                WindowEvent::KeyboardInput { event, .. }
                    if event.state.is_pressed()
                        && event.logical_key == Key::Named(NamedKey::Escape) =>
                {
                    view.dismiss_preview();
                    return EventResult::PreventDefault;
                }
                WindowEvent::Focused(false) => view.dismiss_if_inactive(),
                WindowEvent::MouseWheel { .. } => view.dismiss_preview(),
                WindowEvent::MouseInput {
                    state: ElementState::Pressed,
                    ..
                }
                | WindowEvent::Touch(_)
                    if view.screen_preview.borrow().is_none()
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
                view.cancel_preview();
            }
            slint::CloseRequestResponse::HideWindow
        });
        let view = Rc::clone(&browser);
        window.on_preview_ready(move |revision, index, hover_id, image, error| {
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
                        .hovered
                        .get()
                        .is_some_and(|anchor| anchor.index == index as usize)
                {
                    view.present_preview(&window, image, error);
                }
                view.request_preview(&window);
            }
        });
        let view = Rc::clone(&browser);
        window.on_thumbnail_ready(move |revision, index, image, loaded, elapsed| {
            let stats = {
                let mut state = view.state.borrow_mut();
                let index = index as usize;
                let request = state.pending.remove(&(revision, index));
                if let Some(request) = request.filter(|_| revision == state.revision) {
                    let old_image = state
                        .cache
                        .iter()
                        .position(|cached| cached.index == index)
                        .and_then(|offset| state.cache.remove(offset))
                        .and_then(|cached| cached.image);
                    let image = if loaded { Some(image) } else { old_image };
                    state.cache.push_back(CachedThumbnail {
                        index,
                        edge: request.edge,
                        image,
                    });
                    if loaded {
                        state.thumbnail_times.push_back(elapsed);
                        if state.thumbnail_times.len() > 24 {
                            state.thumbnail_times.pop_front();
                        }
                    }
                    let mut times: Vec<_> = state.thumbnail_times.iter().copied().collect();
                    times.sort_unstable();
                    times
                        .get(times.len() / 2)
                        .map(|&median| (times.len(), median, request.edge))
                } else {
                    None
                }
            };
            if let (Some(window), Some((count, median, edge))) = (view.window.upgrade(), stats) {
                window.set_thumbnail_report(
                    format!(
                        "最近 {count} 张缩略图，单页耗时中位数 {median} ms，最近请求长边 {edge} px"
                    )
                    .into(),
                );
            }
            view.refresh();
        });
        let view = Rc::clone(&browser);
        window.on_toggle_page(move |index| {
            if let Some(page) = view
                .state
                .borrow_mut()
                .pages
                .entries
                .get_mut(index as usize)
            {
                page.selected = !page.selected;
            }
            view.selection_changed();
        });
        let view = Rc::clone(&browser);
        window.on_select_all(move |selected| {
            for page in &mut view.state.borrow_mut().pages.entries {
                page.selected = selected;
            }
            if !selected {
                if let Some(window) = view.window.upgrade() {
                    window.set_page_ranges("".into());
                }
            }
            view.selection_changed();
        });
        let view = Rc::clone(&browser);
        window.on_invert_selection(move || {
            for page in &mut view.state.borrow_mut().pages.entries {
                page.selected = !page.selected;
            }
            view.selection_changed();
        });
        let view = Rc::clone(&browser);
        window.on_add_page_ranges(move || {
            if let Some(window) = view.window.upgrade() {
                match view.add_page_ranges(&window) {
                    Ok(0) => window.set_status("输入的页面已选中".into()),
                    Ok(added) => window.set_status(format!("已追加 {added} 页").into()),
                    Err(error) => window.set_status(error.into()),
                }
            }
        });
        browser
    }

    fn grid_moved(self: &Rc<Self>) {
        self.cancel_preview();
        self.blocked_hover.set(None);
        if self.state.borrow().is_ofd {
            let view = Rc::downgrade(self);
            self.scroll_timer
                .start(TimerMode::SingleShot, SCROLL_IDLE, move || {
                    if let Some(view) = view.upgrade() {
                        view.refresh();
                    }
                });
        }
        self.refresh();
    }

    fn hover(self: &Rc<Self>, anchor: Anchor, inside: bool) {
        if let Some((index, reentered)) = self.blocked_hover.get() {
            if anchor.index == index {
                // 关闭独立预览时，系统会把静止的鼠标重新送入主窗。
                if inside {
                    self.blocked_hover.set(Some((index, true)));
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
            .is_some_and(|old| old.index == anchor.index);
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
        self.hover_timer.stop();
        self.dismiss_timer.stop();
        self.hovered.set(None);
        self.preview_id.set(self.preview_id.get().wrapping_add(1));
        self.preview_needed.set(None);
        self.preview_screen.borrow_mut().take();
        let screen = self.screen_preview.borrow_mut().take();
        if let Some(preview) = screen {
            // 在当前窗口事件返回后再释放 Wayland surface。
            Timer::single_shot(Duration::ZERO, move || {
                let _ = preview.hide();
            });
        }
        if let Some(window) = self.window.upgrade() {
            if window.get_preview_visible() {
                window.set_preview_visible(false);
                window.set_preview_image(Image::default());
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
                            view.blocked_hover.set(Some((anchor.index, false)));
                        }
                        view.cancel_preview();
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
                && !view
                    .screen_preview
                    .borrow()
                    .as_ref()
                    .is_some_and(|preview| focused(preview.window()))
            {
                view.dismiss_preview();
            }
        });
    }

    fn show_preview(self: &Rc<Self>) {
        let (Some(window), Some(anchor)) = (self.window.upgrade(), self.hovered.get()) else {
            return;
        };
        if window.get_busy()
            || self.scroll_timer.running()
            || window
                .window()
                .with_winit_window(|native| native.has_focus())
                == Some(false)
        {
            return;
        }
        let (ratio, thumbnail) = {
            let state = self.state.borrow();
            let Some(&ratio) = state.ratios.get(anchor.index) else {
                return;
            };
            let thumbnail = state
                .cache
                .iter()
                .find(|cached| cached.index == anchor.index)
                .and_then(|cached| cached.image.clone());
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
        self.preview_needed.set(Some((anchor.index, size)));
        self.request_preview(&window);
    }

    fn request_preview(&self, window: &MainWindow) {
        if let Some((index, size)) = self.preview_needed.get() {
            let mut state = self.state.borrow_mut();
            if state.preview_pending.is_none() && !window.get_busy() {
                self.preview_needed.set(None);
                let hover_id = self.preview_id.get();
                if self
                    .worker
                    .send(Job::Preview(state.revision, index, size, hover_id))
                    .is_ok()
                {
                    state.preview_pending = Some(hover_id);
                } else {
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
            window.set_status(error);
            return;
        }
        if image.size().width == 0 || image.size().height == 0 {
            return;
        }
        if let Some(screen) = screen {
            let view = Rc::downgrade(self);
            let hover_id = self.preview_id.get();
            match screen.show(image.clone(), move || {
                if let Some(view) = view
                    .upgrade()
                    .filter(|view| view.preview_id.get() == hover_id)
                {
                    view.dismiss_preview();
                }
            }) {
                Ok(preview) => {
                    self.screen_preview.replace(Some(preview));
                    return;
                }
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

    pub fn export_pages(&self, window: &MainWindow) -> Result<BTreeSet<u32>, String> {
        if !window.get_page_ranges().trim().is_empty() {
            self.add_page_ranges(window)?;
        }
        let pages = self.state.borrow().pages.selected_pages();
        if pages.is_empty() {
            return Err("请选择要导出的页面".into());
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
            let count = self
                .state
                .borrow()
                .pages
                .entries
                .iter()
                .filter(|page| page.selected)
                .count();
            window.set_selected_count(count as i32);
            self.refresh();
        }
    }

    fn refresh(&self) {
        let Some(window) = self.window.upgrade() else {
            return;
        };
        let (thumbnails, content_height, scroll_target) = {
            let mut state = self.state.borrow_mut();
            let columns = window.get_grid_columns().max(1) as usize;
            let paper_width = window.get_paper_width().max(1.0);
            let scroll = window.get_grid_scroll_top();
            let mut scroll_target = None;
            if !state
                .grid
                .as_ref()
                .is_some_and(|grid| grid.matches(columns, paper_width))
            {
                let grid = Grid::new(columns, paper_width, &state.ratios);
                if let Some(old) = &state.grid {
                    let page = old.visible(scroll, 1.0, state.ratios.len()).start;
                    if page < state.ratios.len() && scroll > 0.0 {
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
                state.ratios.len(),
            );
            let capacity = CACHE_PAGES.max(visible.len());
            let mut bytes: usize = state.cache.iter().map(CachedThumbnail::bytes).sum();
            while state.cache.len() > capacity || bytes > CACHE_BYTES {
                let Some(slot) = state
                    .cache
                    .iter()
                    .position(|cached| !visible.contains(&cached.index))
                else {
                    break;
                };
                bytes -= state.cache.remove(slot).unwrap().bytes();
            }
            let grid = state.grid.as_ref().unwrap();
            let mut missing = Vec::new();
            let mut upgrades = Vec::new();
            let scale = window.window().scale_factor();
            let visible_range = visible.clone();
            let thumbnails: Vec<_> = visible
                .map(|index| {
                    let page = &state.pages.entries[index];
                    let paper_height = Grid::paper_height(paper_width, state.ratios[index]);
                    let edge = thumbnail_edge(paper_width, paper_height, scale);
                    let result = state.cache.iter().find(|cached| cached.index == index);
                    match result {
                        None => missing.push((index, edge)),
                        Some(cached) if cached.edge < edge => upgrades.push((index, edge)),
                        _ => {}
                    }
                    Thumbnail {
                        index: index as i32,
                        top: grid.top(index),
                        paper_height,
                        image: result
                            .and_then(|cached| cached.image.clone())
                            .unwrap_or_default(),
                        ready: result.is_some(),
                        failed: result.is_some_and(|cached| cached.image.is_none()),
                        selected: page.selected,
                    }
                })
                .collect();
            #[cfg(feature = "desktop")]
            let mut prefetch = Vec::new();
            #[cfg(not(feature = "desktop"))]
            let prefetch: Vec<(usize, u32)> = Vec::new();
            #[cfg(feature = "desktop")]
            if missing.is_empty() && upgrades.is_empty() && !visible_range.is_empty() {
                let total = state.ratios.len();
                let next_end = (visible_range.end + columns).min(total);
                let prev_start = visible_range.start.saturating_sub(columns);
                for index in (visible_range.end..next_end).chain(prev_start..visible_range.start) {
                    let paper_height = Grid::paper_height(paper_width, state.ratios[index]);
                    let edge = thumbnail_edge(paper_width, paper_height, scale);
                    let cached = state.cache.iter().find(|cached| cached.index == index);
                    if cached.is_none_or(|cached| cached.edge < edge) {
                        prefetch.push((index, edge));
                    }
                }
            }
            let _ = &visible_range;
            if !window.get_busy() && !self.scroll_timer.running() {
                let limit = thumbnails::worker_count();
                let revision = state.revision;
                let active = state
                    .pending
                    .keys()
                    .filter(|(rev, _)| *rev == revision)
                    .count();
                let mut available = limit.saturating_sub(active);
                for (index, edge) in missing
                    .into_iter()
                    .chain(upgrades)
                    .chain(prefetch)
                {
                    if available == 0 {
                        break;
                    }
                    let key = (revision, index);
                    if let std::collections::btree_map::Entry::Vacant(slot) =
                        state.pending.entry(key)
                    {
                        if self
                            .worker
                            .send(Job::Thumbnail(key.0, key.1, edge))
                            .is_err()
                        {
                            break;
                        }
                        slot.insert(ThumbnailRequest { edge });
                        available -= 1;
                    }
                }
            }
            (
                thumbnails,
                content_height,
                scroll_target.map(|top| top.min(max_scroll)),
            )
        };
        window.set_grid_content_height(content_height);
        if let Some(top) = scroll_target {
            window.invoke_scroll_thumbnail_grid(top);
        }
        self.update_tiles(thumbnails);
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

fn thumbnail_edge(width: f32, height: f32, scale: f32) -> u32 {
    let pixels = (width.max(height) * scale).ceil().clamp(192.0, 1024.0) as u32;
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
        struct TestPlatform(Rc<MinimalSoftwareWindow>, Rc<Cell<Duration>>);
        impl Platform for TestPlatform {
            fn create_window_adapter(&self) -> Result<Rc<dyn WindowAdapter>, PlatformError> {
                Ok(self.0.clone())
            }
            fn duration_since_start(&self) -> Duration {
                self.1.get()
            }
        }
        let adapter = MinimalSoftwareWindow::new(RepaintBufferType::NewBuffer);
        let clock = Rc::new(Cell::new(Duration::ZERO));
        let context =
            slint::platform::set_platform(Box::new(TestPlatform(adapter.clone(), clock.clone())));
        assert!(context.is_ok());
        let window = MainWindow::new().unwrap();
        window.show().unwrap();
        adapter.set_size(slint::PhysicalSize::new(1100, 760));
        (window, clock)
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
        browser.refresh();
        for expected in 0..limit {
            assert!(
                matches!(requests.try_recv(), Ok(Job::Thumbnail(1, page, _)) if page == expected)
            );
        }
        assert!(matches!(requests.try_recv(), Err(TryRecvError::Empty)));
        assert!(window.get_thumbnails().row_count() <= 36);
        update_timers_and_animations();
        let cursor = slint::LogicalPosition::new(80.0, 150.0);
        window
            .window()
            .dispatch_event(WindowEvent::PointerMoved { position: cursor });
        update_timers_and_animations();
        assert!(!window.get_preview_visible());
        clock.set(HOVER_DELAY);
        update_timers_and_animations();
        assert!(!window.get_preview_visible());
        let Ok(Job::Preview(1, 0, size, hover_id)) = requests.try_recv() else {
            panic!("悬停后应请求大图");
        };
        assert!(size.height > 600);
        assert!((window.get_anchor_x() - cursor.x).abs() < 1.0);
        let detail = Image::from_rgba8(slint::SharedPixelBuffer::new(80, 120));
        window.invoke_preview_ready(1, 0, hover_id.wrapping_sub(1), detail.clone(), "".into());
        assert!(!window.get_preview_visible());
        window.invoke_preview_ready(1, 0, hover_id, detail, "".into());
        assert!(window.get_preview_visible());
        assert_eq!(window.get_preview_image().size().height, 120);
        let paper = window.get_anchor_paper();
        assert!(window.get_preview_x() > paper.right);

        let moved = slint::LogicalPosition::new(paper.right - 6.0, cursor.y + 50.0);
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
            position: slint::LogicalPosition::new(280.0, 150.0),
        });
        update_timers_and_animations();
        assert!(!window.get_preview_visible());
        clock.set(HOVER_DELAY * 3);
        update_timers_and_animations();
        assert!(!window.get_preview_visible());
        let Ok(Job::Preview(1, 1, _, hover_id)) = requests.try_recv() else {
            panic!("换页后应请求新大图");
        };

        window
            .window()
            .dispatch_event(WindowEvent::PointerScrolled {
                position: slint::LogicalPosition::new(100.0, 150.0),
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
            matches!(requests.try_recv(), Ok(Job::Thumbnail(1, index, _)) if index == first_visible)
        );

        window.invoke_document_opened(2, ratios(), false);
        window.invoke_reset_thumbnail_scroll();
        window.invoke_thumbnail_ready(1, first_visible as i32, Image::default(), true, 20);
        for expected in 0..limit {
            assert!(
                matches!(requests.try_recv(), Ok(Job::Thumbnail(2, page, _)) if page == expected)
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
                matches!(requests.try_recv(), Ok(Job::Thumbnail(3, page, _)) if page == expected)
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
            matches!(requests.try_recv(), Ok(Job::Thumbnail(3, index, _)) if index >= initial_ofd)
        );
        while let Ok(job) = requests.try_recv() {
            assert!(matches!(job, Job::Thumbnail(3, index, _) if index >= initial_ofd));
        }

        window.invoke_document_opened(4, ratios(), false);
        browser.refresh();
        assert!(matches!(requests.try_recv(), Ok(Job::Thumbnail(4, _, _))));
    }

    #[test]
    fn dismissing_an_unrendered_hover_discards_late_pixels() {
        let (window, clock) = test_window();
        let (sender, requests) = channel();
        let browser = Browser::connect(&window, sender);
        window.invoke_document_opened(1, [1.4].into(), false);
        window.set_page_count(1);
        browser.refresh();
        assert!(matches!(requests.try_recv(), Ok(Job::Thumbnail(1, 0, _))));
        update_timers_and_animations();

        window.invoke_hover_thumbnail(0, true, 80.0, 150.0, ThumbnailBounds::default());
        clock.set(HOVER_DELAY);
        update_timers_and_animations();
        let Ok(Job::Preview(1, 0, _, hover_id)) = requests.try_recv() else {
            panic!("还没有缩略图时应在后台请求大图");
        };
        assert!(!window.get_preview_visible());
        browser.dismiss_preview();
        update_timers_and_animations();

        let image = Image::from_rgba8(slint::SharedPixelBuffer::new(80, 120));
        window.invoke_preview_ready(1, 0, hover_id, image, "".into());
        assert!(!window.get_preview_visible());
        window.invoke_hover_thumbnail(0, true, 80.0, 150.0, ThumbnailBounds::default());
        clock.set(HOVER_DELAY * 2);
        update_timers_and_animations();
        assert!(matches!(requests.try_recv(), Err(TryRecvError::Empty)));
    }

    #[test]
    fn wider_columns_keep_the_old_image_and_request_more_pixels_after_settling() {
        let (window, clock) = test_window();
        let (sender, requests) = channel();
        let browser = Browser::connect(&window, sender);
        update_timers_and_animations();
        window.invoke_document_opened(1, [std::f32::consts::SQRT_2; 3].into(), true);
        window.set_page_count(3);
        browser.refresh();
        let old = Image::from_rgb8(slint::SharedPixelBuffer::new(64, 90));
        let mut old_edge = 0;
        for index in 0..3 {
            let Ok(Job::Thumbnail(1, page, edge)) = requests.try_recv() else {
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
        assert!(matches!(requests.try_recv(), Ok(Job::Thumbnail(1, 0, edge)) if edge > old_edge));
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
}
