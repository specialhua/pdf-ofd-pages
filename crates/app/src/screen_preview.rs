use crate::{document::PreviewSize, memory, DetailWindow, ScreenPreview};
use slint::winit_030::{
    winit::{
        event::{ElementState, MouseButton, WindowEvent},
        keyboard::{Key, NamedKey},
        monitor::MonitorHandle,
    },
    EventResult, WinitWindowAccessor,
};
use slint::{ComponentHandle, Image, PlatformError, Timer, Window};
use std::cell::{Cell, RefCell};
use std::rc::Rc;
use std::time::Duration;

pub(crate) const COVERAGE: f64 = 0.96;
/// 独立预览窗隐藏后若连续 3 秒未再悬停，则销毁窗口以释放第二份窗口缓冲 / GL 上下文。
const IDLE_WINDOW_TTL: Duration = Duration::from_secs(3);

fn monitor_at(
    window: &slint::winit_030::winit::window::Window,
    x: f64,
    y: f64,
) -> Option<MonitorHandle> {
    let anchor_monitor = window.available_monitors().find(|monitor| {
        let origin = monitor.position().cast::<f64>();
        let size = monitor.size().cast::<f64>();
        x >= origin.x && x < origin.x + size.width && y >= origin.y && y < origin.y + size.height
    });
    anchor_monitor
        .or_else(|| window.current_monitor())
        .or_else(|| window.available_monitors().next())
}

// 无边框窗覆盖指针所在显示器。不要改变主窗的尺寸、最大化状态或桌面空间。
pub fn detail_window(main: &Window, x: f32, y: f32) -> Option<DetailWindow> {
    let (monitor, positioned) = main.with_winit_window(|window| {
        if window.fullscreen().is_some() {
            return None;
        }
        if let Ok(origin) = window.inner_position() {
            let scale = window.scale_factor();
            let monitor = monitor_at(
                window,
                origin.x as f64 + x as f64 * scale,
                origin.y as f64 + y as f64 * scale,
            )?;
            Some((monitor, true))
        } else {
            // Wayland 没有全局坐标，交给合成器处理无边框全屏。
            Some((window.current_monitor()?, false))
        }
    })??;
    let detail = DetailWindow::new().ok()?;
    detail.set_coverage(COVERAGE as f32);
    if positioned {
        let origin = monitor.position();
        detail
            .window()
            .set_position(slint::PhysicalPosition::new(origin.x, origin.y));
    }
    let size = monitor.size();
    detail
        .window()
        .set_size(slint::PhysicalSize::new(size.width, size.height));
    if !positioned {
        detail.window().set_fullscreen(true);
    }
    Some(detail)
}

/// 两个窗口可能处于不同缩放比例的屏幕。经物理桌面坐标换算逻辑坐标。
pub fn cursor_between(from: &Window, to: &Window, x: f32, y: f32) -> Option<(f32, f32)> {
    let origin = from.with_winit_window(|w| w.inner_position().ok())??;
    let target = to.with_winit_window(|w| w.inner_position().ok())??;
    let convert = |v: f32, start: i32, end: i32| {
        ((start - end) as f32 + v * from.scale_factor()) / to.scale_factor()
    };
    Some((
        convert(x, origin.x, target.x),
        convert(y, origin.y, target.y),
    ))
}

pub struct Screen {
    monitor: MonitorHandle,
    available: PreviewSize,
    edge_x: i32,
    on_right: bool,
    anchor_y: i32,
}

impl Screen {
    pub fn for_window(main: &Window, x: f32, y: f32, left: f32, right: f32) -> Option<Self> {
        main.with_winit_window(|window| {
            if window.is_maximized() || window.fullscreen().is_some() {
                return None;
            }
            // Wayland 普通窗口无全局定位接口，沿用贴在主窗里的预览。
            let origin = window.inner_position().ok()?;
            let scale = window.scale_factor();
            let global_x = |x| f64::from(origin.x) + f64::from(x) * scale;
            let x = global_x(x);
            let y = f64::from(origin.y) + f64::from(y) * scale;
            let monitor = monitor_at(window, x, y)?;
            let monitor_size = monitor.size();
            let start = f64::from(monitor.position().x);
            let end = start + f64::from(monitor_size.width);
            let gap = 10.0 * scale;
            let left_edge = global_x(left).clamp(start, end) - gap;
            let right_edge = global_x(right).clamp(start, end) + gap;
            let left_space = left_edge - start;
            let right_space = end - right_edge;
            let on_right = right_space >= left_space;
            let width = left_space
                .max(right_space)
                .min(f64::from(monitor_size.width) * COVERAGE);
            if width < 56.0 * scale {
                return None;
            }
            Some(Self {
                monitor,
                available: PreviewSize {
                    width: width.floor() as u32,
                    height: (f64::from(monitor_size.height) * COVERAGE)
                        .floor()
                        .max(1.0) as u32,
                },
                edge_x: if on_right {
                    right_edge.ceil()
                } else {
                    left_edge.floor()
                } as i32,
                on_right,
                anchor_y: y.round() as i32,
            })
        })?
    }

    pub fn size(&self) -> PreviewSize {
        self.available
    }
}

pub enum PreviewAction {
    Dismiss,
    Space,
    Middle,
}

type DismissCallback = Rc<RefCell<Option<Rc<dyn Fn(PreviewAction)>>>>;

/// 短期复用独立预览窗口实例，隐藏后若超过 3 秒无再次悬停则自动销毁以释放第二份窗口缓冲。
#[derive(Default)]
pub struct ScreenPreviewHost {
    window: Rc<RefCell<Option<ScreenPreview>>>,
    dismiss: DismissCallback,
    focused: Rc<Cell<bool>>,
    visible: Rc<Cell<bool>>,
    generation: Rc<Cell<u64>>,
}

impl ScreenPreviewHost {
    pub fn show(
        &self,
        screen: Screen,
        image: Image,
        dismiss: impl Fn(PreviewAction) + 'static,
    ) -> Result<(), PlatformError> {
        let mut slot = self.window.borrow_mut();
        let created = slot.is_none();
        if slot.is_none() {
            let preview = ScreenPreview::new()?;
            let dismiss_ref = Rc::clone(&self.dismiss);
            let focused_ref = Rc::clone(&self.focused);
            let window = preview.window();
            let modified = Cell::new(false);
            let dismiss_on_input = Rc::clone(&dismiss_ref);
            window.on_winit_window_event(move |_, event| {
                // 独立悬停窗可能持有键盘焦点。先释放回调借用，再切回主窗。
                if let WindowEvent::ModifiersChanged(mods) = event {
                    modified.set(!mods.state().is_empty());
                }
                if let WindowEvent::KeyboardInput {
                    event,
                    is_synthetic: false,
                    ..
                } = event
                {
                    if !modified.get()
                        && event.state.is_pressed()
                        && event.logical_key == Key::Named(NamedKey::Space)
                    {
                        let action = dismiss_on_input.borrow().clone();
                        if let Some(cb) = action.filter(|_| !event.repeat) {
                            cb(PreviewAction::Space);
                        }
                        return EventResult::PreventDefault;
                    }
                }
                if let WindowEvent::MouseInput {
                    button: MouseButton::Middle,
                    state,
                    ..
                } = event
                {
                    let action = dismiss_on_input.borrow().clone();
                    if let Some(cb) = action.filter(|_| state.is_pressed()) {
                        cb(PreviewAction::Middle);
                    }
                    return EventResult::PreventDefault;
                }
                let close = match event {
                    WindowEvent::CursorEntered { .. }
                    | WindowEvent::MouseWheel { .. }
                    | WindowEvent::MouseInput {
                        state: ElementState::Pressed,
                        ..
                    }
                    | WindowEvent::Touch(_) => true,
                    WindowEvent::KeyboardInput { event, .. } => {
                        event.state.is_pressed()
                            && event.logical_key == Key::Named(NamedKey::Escape)
                    }
                    WindowEvent::Focused(active) => {
                        let lost_focus = focused_ref.get() && !active;
                        focused_ref.set(*active);
                        lost_focus
                    }
                    _ => false,
                };
                if close {
                    if let Some(cb) = dismiss_on_input.borrow().as_ref() {
                        cb(PreviewAction::Dismiss);
                    }
                    EventResult::PreventDefault
                } else {
                    EventResult::Propagate
                }
            });
            window.on_close_requested(move || {
                if let Some(cb) = dismiss_ref.borrow().as_ref() {
                    cb(PreviewAction::Dismiss);
                }
                slint::CloseRequestResponse::KeepWindowShown
            });
            *slot = Some(preview);
        }

        let preview = slot.as_ref().unwrap();
        let page = image.size();
        let size = fitted_size(screen.size(), page.width, page.height);
        preview.set_page_image(image);
        let window = preview.window();
        let monitor_size = screen.monitor.size();
        let origin = screen.monitor.position();
        let x = if screen.on_right {
            screen.edge_x
        } else {
            screen.edge_x - size.width as i32
        };
        let y = (screen.anchor_y - (size.height / 2) as i32).clamp(
            origin.y,
            origin.y + (monitor_size.height - size.height) as i32,
        );
        window.set_position(slint::PhysicalPosition::new(x, y));
        window.set_size(size);

        *self.dismiss.borrow_mut() = Some(Rc::new(dismiss));
        self.focused.set(false);
        self.visible.set(true);
        self.generation.set(self.generation.get().wrapping_add(1));

        preview.show()?;
        #[cfg(target_os = "windows")]
        if created {
            use slint::winit_030::winit::platform::windows::WindowExtWindows;
            let _ = window.with_winit_window(|native| native.set_skip_taskbar(true));
        }
        #[cfg(not(target_os = "windows"))]
        let _ = created;
        Ok(())
    }

    pub fn hide(&self) {
        self.dismiss.borrow_mut().take();
        self.focused.set(false);
        if !self.visible.replace(false) {
            return;
        }
        let gen = self.generation.get().wrapping_add(1);
        self.generation.set(gen);
        let weak = self
            .window
            .borrow()
            .as_ref()
            .map(|preview| {
                // 立即清空大图句柄，让 CPU 像素与 GPU 纹理即时释放。
                preview.set_page_image(Image::default());
                preview.as_weak()
            });
        if let Some(weak) = weak {
            let generation = Rc::clone(&self.generation);
            // 在当前窗口事件返回后再隐藏窗口，避免事件回调重入。
            Timer::single_shot(Duration::ZERO, move || {
                if generation.get() == gen {
                    if let Some(preview) = weak.upgrade() {
                        let _ = preview.hide();
                    }
                }
            });
            let generation = Rc::clone(&self.generation);
            let window_slot = Rc::clone(&self.window);
            Timer::single_shot(IDLE_WINDOW_TTL, move || {
                if generation.get() == gen {
                    if let Some(preview) = window_slot.borrow_mut().take() {
                        preview.set_page_image(Image::default());
                        let _ = preview.hide();
                        drop(preview);
                        memory::trim();
                    }
                }
            });
        }
    }

    pub fn image(&self) -> Option<Image> {
        self.window
            .borrow()
            .as_ref()
            .map(|window| window.get_page_image())
    }

    pub fn is_visible(&self) -> bool {
        self.visible.get()
    }

    pub fn has_focus(&self) -> bool {
        if !self.visible.get() {
            return false;
        }
        self.window
            .borrow()
            .as_ref()
            .is_some_and(|preview| {
                preview
                    .window()
                    .with_winit_window(|native| native.has_focus())
                    == Some(true)
            })
    }

    /// 主窗口关闭时销毁复用的预览窗，确保事件循环能够干净退出。
    pub fn destroy(&self) {
        self.dismiss.borrow_mut().take();
        self.focused.set(false);
        self.visible.set(false);
        self.generation.set(self.generation.get().wrapping_add(1));
        if let Some(preview) = self.window.borrow_mut().take() {
            preview.set_page_image(Image::default());
            let _ = preview.hide();
        }
    }
}

fn fitted_size(bounds: PreviewSize, page_width: u32, page_height: u32) -> slint::PhysicalSize {
    let width = f64::from(page_width.max(1));
    let height = f64::from(page_height.max(1));
    let scale = (f64::from(bounds.width) / width).min(f64::from(bounds.height) / height);
    slint::PhysicalSize::new(
        (width * scale).round().max(1.0) as u32,
        (height * scale).round().max(1.0) as u32,
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn preview_window_fits_the_paper_without_letterboxing() {
        let bounds = PreviewSize {
            width: 1843,
            height: 1036,
        };
        assert_eq!(
            fitted_size(bounds, 600, 900),
            slint::PhysicalSize::new(691, 1036)
        );
        assert_eq!(
            fitted_size(bounds, 1800, 900),
            slint::PhysicalSize::new(1843, 922)
        );
    }
}
