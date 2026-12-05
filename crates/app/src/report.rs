//! 真机测试用的环境信息。

use crate::{fonts, memory, thumbnails, window_backend};
use std::process::Command;

fn run(program: &str, args: &[&str]) -> String {
    Command::new(program)
        .args(args)
        .output()
        .ok()
        .and_then(|out| {
            String::from_utf8_lossy(&out.stdout)
                .lines()
                .map(str::trim)
                .find(|line| !line.is_empty())
                .map(str::to_owned)
        })
        .unwrap_or_else(|| "未找到".into())
}

fn chinese_fonts(db: &fontdb::Database) -> String {
    let mut chinese: Vec<_> = db
        .faces()
        .flat_map(|face| face.families.iter().map(|(name, _)| name.as_str()))
        .filter(|name| {
            name.chars().any(|c| ('\u{4e00}'..='\u{9fff}').contains(&c))
                || [
                    "CJK SC",
                    "SimSun",
                    "NSimSun",
                    "SimHei",
                    "Song",
                    "Hei",
                    "Kai",
                    "Fang",
                    "YaHei",
                    "DengXian",
                    "YouYuan",
                    "LiSu",
                    "UMing",
                    "UKai",
                    "PingFang",
                    "STSong",
                    "STHeiti",
                    "STKaiti",
                    "STFangsong",
                    "Hiragino",
                ]
                .iter()
                .any(|key| name.contains(key))
        })
        .collect();
    chinese.sort_unstable();
    chinese.dedup();
    if chinese.is_empty() {
        "无".into()
    } else {
        chinese.join("、")
    }
}

#[cfg(target_os = "macos")]
pub fn environment(backend: &str) -> String {
    let name = run("sw_vers", &["-productName"]);
    let version = run("sw_vers", &["-productVersion"]);
    let build = run("sw_vers", &["-buildVersion"]);
    let os = if name == "未找到" || version == "未找到" {
        std::env::consts::OS.to_owned()
    } else if build == "未找到" {
        format!("{name} {version}")
    } else {
        format!("{name} {version} ({build})")
    };
    let started = std::time::Instant::now();
    let db = fonts::system();
    let font_ms = started.elapsed().as_millis();
    format!(
        "版本：{}\n档位：{}\n系统：{os}\n架构：{}，{} 核（缩略图线程 {}）\n内存分配：{}\n窗口后端：{backend}\n渲染模式：{}\n系统字体：{} 个，加载 {font_ms} ms\n中文字体：{}\n",
        env!("CARGO_PKG_VERSION"),
        window_backend::build_profile(),
        std::env::consts::ARCH,
        std::thread::available_parallelism().map_or(0, |n| n.get()),
        thumbnails::worker_count(),
        memory::allocator_name(),
        window_backend::renderer_mode(),
        db.len(),
        chinese_fonts(db),
    )
}

#[cfg(target_os = "windows")]
pub fn environment(backend: &str) -> String {
    let os = run("cmd", &["/C", "ver"]);
    let os = if os == "未找到" {
        std::env::consts::OS.to_owned()
    } else {
        os
    };
    let started = std::time::Instant::now();
    let db = fonts::system();
    let font_ms = started.elapsed().as_millis();
    format!(
        "版本：{}\n档位：{}\n系统：{os}\n架构：{}，{} 核（缩略图线程 {}）\n内存分配：{}\n窗口后端：{backend}\n渲染模式：{}\n系统字体：{} 个，加载 {font_ms} ms\n中文字体：{}\n",
        env!("CARGO_PKG_VERSION"),
        window_backend::build_profile(),
        std::env::consts::ARCH,
        std::thread::available_parallelism().map_or(0, |n| n.get()),
        thumbnails::worker_count(),
        memory::allocator_name(),
        window_backend::renderer_mode(),
        db.len(),
        chinese_fonts(db),
    )
}

#[cfg(not(any(target_os = "macos", target_os = "windows")))]
pub fn environment(backend: &str) -> String {
    let os = std::fs::read_to_string("/etc/os-release").unwrap_or_default();
    let os = os
        .lines()
        .find_map(|line| line.strip_prefix("PRETTY_NAME="))
        .unwrap_or(std::env::consts::OS)
        .trim_matches('"')
        .to_owned();
    let var = |name: &str| std::env::var(name).unwrap_or_else(|_| "-".into());
    let started = std::time::Instant::now();
    let db = fonts::system();
    let font_ms = started.elapsed().as_millis();
    format!(
        "版本：{}\n档位：{}\n系统：{os}\n架构：{}，{} 核（缩略图线程 {}）\nglibc：{}\n内存分配：{}\n会话：{}，DISPLAY={}，WAYLAND={}\n窗口后端：{backend}\n渲染模式：{}\nzenity：{}\n系统字体：{} 个，加载 {font_ms} ms\n中文字体：{}\n",
        env!("CARGO_PKG_VERSION"),
        window_backend::build_profile(),
        std::env::consts::ARCH,
        std::thread::available_parallelism().map_or(0, |n| n.get()),
        thumbnails::worker_count(),
        run("getconf", &["GNU_LIBC_VERSION"]),
        memory::allocator_name(),
        var("XDG_SESSION_TYPE"),
        var("DISPLAY"),
        var("WAYLAND_DISPLAY"),
        window_backend::renderer_mode(),
        run("zenity", &["--version"]),
        db.len(),
        chinese_fonts(db),
    )
}

/// 诊断信息同时写到这里，便于从内网带出
pub fn file() -> std::path::PathBuf {
    std::env::temp_dir().join("pdf-ofd-pages-report.txt")
}
