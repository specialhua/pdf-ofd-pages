//! 真机测试用的环境信息。

use crate::fonts;
use std::process::Command;

fn run(program: &str, args: &[&str]) -> String {
    Command::new(program)
        .args(args)
        .output()
        .ok()
        .and_then(|out| String::from_utf8_lossy(&out.stdout).lines().next().map(str::to_owned))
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
                    "Song",
                    "Hei",
                    "Kai",
                    "Fang",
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
        "版本：{}\n系统：{os}\n架构：{}，{} 核\n窗口后端：{backend}\n系统字体：{} 个，加载 {font_ms} ms\n中文字体：{}\n",
        env!("CARGO_PKG_VERSION"),
        std::env::consts::ARCH,
        std::thread::available_parallelism().map_or(0, |n| n.get()),
        db.len(),
        chinese_fonts(db),
    )
}

#[cfg(not(target_os = "macos"))]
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
        "版本：{}\n系统：{os}\n架构：{}，{} 核\nglibc：{}\n会话：{}，DISPLAY={}，WAYLAND={}\n窗口后端：{backend}\nzenity：{}\n系统字体：{} 个，加载 {font_ms} ms\n中文字体：{}\n",
        env!("CARGO_PKG_VERSION"),
        std::env::consts::ARCH,
        std::thread::available_parallelism().map_or(0, |n| n.get()),
        run("getconf", &["GNU_LIBC_VERSION"]),
        var("XDG_SESSION_TYPE"),
        var("DISPLAY"),
        var("WAYLAND_DISPLAY"),
        run("zenity", &["--version"]),
        db.len(),
        chinese_fonts(db),
    )
}

/// 诊断信息同时写到这里，便于从内网带出
pub fn file() -> std::path::PathBuf {
    std::env::temp_dir().join("pdf-ofd-pages-report.txt")
}
