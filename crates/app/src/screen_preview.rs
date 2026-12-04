use crate::{document::PreviewSize, ScreenPreview};
use slint::winit_030::{
    winit::{
        event::{ElementState, WindowEvent},
        keyboard::{Key, NamedKey},
        monitor::MonitorHandle,
    },
    EventResult, WinitWindowAccessor,
};
use slint::{ComponentHandle, Image, PlatformError, Window};
use std::rc::Rc;

const COVERAGE: f64 = 0.96;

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
            let anchor_monitor = window.available_monitors().find(|monitor| {
                let origin = monitor.position().cast::<f64>();
                let size = monitor.size().cast::<f64>();
                x >= origin.x
                    && x < origin.x + size.width
                    && y >= origin.y
                    && y < origin.y + size.height
            });
            let monitor = anchor_monitor
                .or_else(|| window.current_monitor())
                .or_else(|| window.available_monitors().next())?;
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
                    height: (f64::from(monitor_size.height) * COVERAGE).floor().max(1.0) as u32,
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

    pub fn show(
        self,
        image: Image,
        dismiss: impl Fn() + 'static,
    ) -> Result<ScreenPreview, PlatformError> {
        let preview = ScreenPreview::new()?;
        let page = image.size();
        let size = fitted_size(self.size(), page.width, page.height);
        preview.set_page_image(image);
        let window = preview.window();
        let monitor_size = self.monitor.size();
        let origin = self.monitor.position();
        let x = if self.on_right {
            self.edge_x
        } else {
            self.edge_x - size.width as i32
        };
        let y = (self.anchor_y - (size.height / 2) as i32).clamp(
            origin.y,
            origin.y + (monitor_size.height - size.height) as i32,
        );
        window.set_position(slint::PhysicalPosition::new(x, y));
        window.set_size(size);

        let dismiss = Rc::new(dismiss);
        let dismiss_on_input = Rc::clone(&dismiss);
        let mut focused = false;
        window.on_winit_window_event(move |_, event| {
            let close = match event {
                WindowEvent::CursorEntered { .. }
                | WindowEvent::MouseWheel { .. }
                | WindowEvent::MouseInput {
                    state: ElementState::Pressed,
                    ..
                }
                | WindowEvent::Touch(_) => true,
                WindowEvent::KeyboardInput { event, .. } => {
                    event.state.is_pressed() && event.logical_key == Key::Named(NamedKey::Escape)
                }
                WindowEvent::Focused(active) => {
                    let lost_focus = focused && !active;
                    focused = *active;
                    lost_focus
                }
                _ => false,
            };
            if close {
                dismiss_on_input();
                EventResult::PreventDefault
            } else {
                EventResult::Propagate
            }
        });
        window.on_close_requested(move || {
            dismiss();
            slint::CloseRequestResponse::KeepWindowShown
        });

        preview.show()?;
        #[cfg(target_os = "windows")]
        {
            use slint::winit_030::winit::platform::windows::WindowExtWindows;
            let _ = window.with_winit_window(|native| native.set_skip_taskbar(true));
        }
        Ok(preview)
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
