use slint::{BackendSelector, PlatformError};

#[cfg(feature = "desktop")]
const RENDERER_OVERRIDE: &str = "PDF_OFD_PAGES_RENDERER";

pub fn build_profile() -> &'static str {
    if cfg!(feature = "desktop") {
        "通用桌面版 (desktop)"
    } else {
        "兼容版 (compat)"
    }
}

pub fn renderer_mode() -> &'static str {
    #[cfg(feature = "desktop")]
    {
        match configured_renderer().as_deref() {
            Some("software") => "软件渲染（环境变量指定）",
            Some("femtovg") => "FemtoVG（环境变量指定）",
            _ => "FemtoVG 硬件加速优先（支持软件回退）",
        }
    }
    #[cfg(not(feature = "desktop"))]
    {
        "纯软件渲染（无显卡驱动依赖）"
    }
}

#[cfg(feature = "desktop")]
fn configured_renderer() -> Option<String> {
    std::env::var(RENDERER_OVERRIDE)
        .ok()
        .map(|value| value.trim().to_ascii_lowercase())
        .filter(|value| !value.is_empty())
}

fn base_selector() -> BackendSelector {
    let selector = BackendSelector::new().backend_name("winit".into());
    #[cfg(feature = "desktop")]
    {
        match configured_renderer().as_deref() {
            Some("software") => return selector.renderer_name("software".into()),
            Some("femtovg") => return selector.renderer_name("femtovg".into()),
            _ => {}
        }
    }
    selector
}

pub fn select() -> Result<&'static str, PlatformError> {
    let selector = base_selector();
    #[cfg(target_os = "linux")]
    {
        select_linux(selector)
    }
    #[cfg(target_os = "macos")]
    {
        selector.select().map(|()| "macOS (AppKit)")
    }
    #[cfg(target_os = "windows")]
    {
        selector.select().map(|()| "Windows (Win32)")
    }
    #[cfg(not(any(target_os = "linux", target_os = "macos", target_os = "windows")))]
    {
        selector.select().map(|()| "自动")
    }
}

#[cfg(target_os = "linux")]
fn select_linux(selector: BackendSelector) -> Result<&'static str, PlatformError> {
    use slint::winit_030::winit::{
        event_loop::EventLoop,
        platform::{wayland::EventLoopBuilderExtWayland, x11::EventLoopBuilderExtX11},
    };

    const BACKEND_OVERRIDE: &str = "PDF_OFD_PAGES_WINDOW_BACKEND";
    let mut builder = EventLoop::with_user_event();
    if std::env::var(BACKEND_OVERRIDE).as_deref() == Ok("wayland") {
        builder.with_wayland();
        return selector
            .with_winit_event_loop_builder(builder)
            .select()
            .map(|()| "Wayland");
    }

    let has_display = |key| std::env::var_os(key).is_some_and(|value| !value.is_empty());
    let has_x11 = has_display("DISPLAY");
    let has_wayland = has_display("WAYLAND_DISPLAY") || has_display("WAYLAND_SOCKET");
    let os_release = std::fs::read_to_string("/etc/os-release")
        .or_else(|_| std::fs::read_to_string("/usr/lib/os-release"))
        .unwrap_or_default();
    if !prefer_x11(&os_release, has_x11, has_wayland) {
        return selector
            .select()
            .map(|()| if has_wayland { "Wayland" } else { "X11" });
    }

    builder.with_x11();
    match selector.with_winit_event_loop_builder(builder).select() {
        Ok(()) => Ok("X11 / XWayland"),
        Err(error) => {
            // Winit 在初始化失败后同样禁止在当前进程重建事件循环。
            use std::os::unix::process::CommandExt;
            use std::process::Command;

            eprintln!("无法初始化 XWayland，正在使用 Wayland 重试：{error}");
            let executable = std::env::current_exe()
                .map_err(|error| PlatformError::from(format!("无法找到当前程序：{error}")))?;
            let restart_error = Command::new(executable)
                .args(std::env::args_os().skip(1))
                .env(BACKEND_OVERRIDE, "wayland")
                .exec();
            Err(format!("无法使用 Wayland 重新启动：{restart_error}").into())
        }
    }
}

#[cfg(any(target_os = "linux", test))]
fn prefer_x11(os_release: &str, has_x11: bool, has_wayland: bool) -> bool {
    if !has_x11 || !has_wayland {
        return false;
    }
    os_release
        .lines()
        .filter_map(|line| line.split_once('='))
        .any(|(key, value)| {
            let value = value.trim().trim_matches(['\'', '"']);
            match key {
                "ID" => value.eq_ignore_ascii_case("uos"),
                "PRETTY_NAME" | "NAME" => {
                    value.to_ascii_lowercase().contains("uniontech") || value.contains("统信")
                }
                _ => false,
            }
        })
}

#[cfg(test)]
mod tests {
    use super::prefer_x11;

    #[test]
    fn prefers_xwayland_only_in_uos_sessions_with_both_displays() {
        let uos = "ID=uos\nPRETTY_NAME=\"UnionTech OS Desktop 20 Pro\"";
        assert!(prefer_x11(uos, true, true));
        assert!(prefer_x11("ID=deepin\nNAME='统信桌面操作系统'", true, true));
        assert!(!prefer_x11(uos, false, true));
        assert!(!prefer_x11(uos, true, false));
        assert!(!prefer_x11("ID=deepin\nNAME=Deepin", true, true));
        assert!(!prefer_x11("ID=debian", true, true));
    }
}
