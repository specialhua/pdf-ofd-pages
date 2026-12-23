//! 真机测试用的环境信息。

use crate::{browser, fonts, memory, thumbnails, window_backend};
use std::collections::VecDeque;
use std::process::Command;

const MAX_LOG_LINES: usize = 120;

#[derive(Default)]
pub struct DiagnosticLog {
    environment: String,
    entries: VecDeque<(Option<u64>, String)>,
}

impl DiagnosticLog {
    pub fn set_environment(&mut self, environment: String) {
        self.environment = environment;
    }

    pub fn push(&mut self, entry: String) {
        self.push_tagged(None, entry);
    }

    pub fn push_batch(&mut self, batch_id: u64, entry: String) {
        self.push_tagged(Some(batch_id), entry);
    }

    fn push_tagged(&mut self, batch_id: Option<u64>, entry: String) {
        if self.entries.len() >= MAX_LOG_LINES {
            self.entries.pop_front();
        }
        self.entries.push_back((batch_id, entry));
    }

    pub fn patch_batch(&mut self, batch_id: u64, placeholder: &str, replacement: &str) -> bool {
        if let Some((_, text)) = self
            .entries
            .iter_mut()
            .rev()
            .find(|(id, _)| *id == Some(batch_id))
        {
            if text.contains(placeholder) {
                *text = text.replacen(placeholder, replacement, 1);
                return true;
            }
        }
        false
    }

    pub fn format(&self) -> String {
        let mut text = String::new();
        for (i, (_, line)) in self.entries.iter().enumerate() {
            if i > 0 {
                text.push('\n');
            }
            text.push_str(line);
        }
        let env = if self.environment.is_empty() {
            "环境信息加载中…"
        } else {
            self.environment.as_str()
        };
        if text.is_empty() {
            env.to_owned()
        } else {
            format!("{text}\n\n{env}")
        }
    }
}

pub fn format_bytes(bytes: u64) -> String {
    const KB: f64 = 1024.0;
    const MB: f64 = 1024.0 * 1024.0;
    const GB: f64 = 1024.0 * 1024.0 * 1024.0;
    let b = bytes as f64;
    if b >= GB {
        format!("{:.2} GB", b / GB)
    } else if b >= MB {
        format!("{:.2} MB", b / MB)
    } else if b >= KB {
        format!("{:.1} KB", b / KB)
    } else {
        format!("{bytes} B")
    }
}

#[cfg(any(not(any(target_os = "macos", target_os = "windows")), test))]
fn parse_cpu_model(cpuinfo: &str) -> Option<String> {
    for key in ["model name", "Hardware", "cpu model", "Processor"] {
        if let Some(value) = cpuinfo.lines().find_map(|line| {
            let (k, v) = line.split_once(':')?;
            k.trim()
                .eq_ignore_ascii_case(key)
                .then(|| v.trim().to_owned())
                .filter(|v| !v.is_empty())
        }) {
            return Some(value);
        }
    }
    None
}

#[cfg(any(not(any(target_os = "macos", target_os = "windows")), test))]
fn parse_meminfo_summary(meminfo: &str) -> Option<String> {
    let kb_of = |key: &str| -> Option<u64> {
        meminfo.lines().find_map(|line| {
            let rest = line.strip_prefix(key)?.trim();
            rest.split_whitespace().next()?.parse::<u64>().ok()
        })
    };
    let total_kb = kb_of("MemTotal:")?;
    let total = format_bytes(total_kb.saturating_mul(1024));
    match kb_of("MemAvailable:") {
        Some(avail_kb) => Some(format!(
            "总计 {total}，可用 {}",
            format_bytes(avail_kb.saturating_mul(1024))
        )),
        None => Some(format!("总计 {total}")),
    }
}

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

fn is_chinese_font(name: &str) -> bool {
    name.chars().any(|c| ('\u{4e00}'..='\u{9fff}').contains(&c))
        || [
            "CJK SC",
            "CJK",
            "Source Han",
            "WenQuanYi",
            "Fandol",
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
}

fn summarize_chinese_fonts<'a>(names: impl IntoIterator<Item = &'a str>) -> String {
    let mut chinese: Vec<&str> = names.into_iter().filter(|n| is_chinese_font(n)).collect();
    chinese.sort_unstable();
    chinese.dedup();

    let has = |pred: fn(&str, &str) -> bool| {
        chinese.iter().any(|&name| {
            let lower = name.to_ascii_lowercase();
            pred(name, &lower)
        })
    };
    let song = has(|name, lower| {
        (name.contains('宋') && !name.contains("仿宋"))
            || [
                "simsun",
                "stsong",
                "songti",
                "uming",
                "serif cjk",
                "han serif",
                "fandolsong",
                "shusong",
                "xiaobiaosong",
            ]
            .iter()
            .any(|k| lower.contains(k))
    });
    let hei = has(|name, lower| {
        name.contains('黑')
            || name.contains("苹方")
            || name.contains("等线")
            || name.contains("文泉驿")
            || [
                "simhei",
                "stheiti",
                "heiti",
                "yahei",
                "dengxian",
                "pingfang",
                "hiragino sans",
                "sans cjk",
                "han sans",
                "wenquanyi",
                "fandolhei",
            ]
            .iter()
            .any(|k| lower.contains(k))
    });
    let kai = has(|name, lower| {
        name.contains('楷')
            || ["kaiti", "stkaiti", "ukai", "fandolkai", "fzkai", "dfkai"]
                .iter()
                .any(|k| lower.contains(k))
    });
    let fang = has(|name, lower| {
        name.contains("仿宋")
            || ["fangsong", "stfangsong", "fandolfang"]
                .iter()
                .any(|k| lower.contains(k))
    });
    let mark = |ok: bool| if ok { "✓" } else { "✗" };
    format!(
        "中文字体 {} 个，常见四体：宋体 {} / 黑体 {} / 楷体 {} / 仿宋 {}",
        chinese.len(),
        mark(song),
        mark(hei),
        mark(kai),
        mark(fang),
    )
}

fn font_line() -> String {
    let started = std::time::Instant::now();
    let db = fonts::system();
    let font_ms = started.elapsed().as_millis();
    let summary = summarize_chinese_fonts(
        db.faces()
            .flat_map(|face| face.families.iter().map(|(name, _)| name.as_str())),
    );
    format!("系统字体：{} 个（{summary}），加载 {font_ms} ms", db.len())
}

const SLOGAN_SERIF_CANDIDATES: &[&str] = &[
    "Georgia",
    "Noto Serif",
    "DejaVu Serif",
    "Liberation Serif",
    "Noto Serif CJK SC",
    "FreeSerif",
];

pub fn about_architecture() -> String {
    let os = match std::env::consts::OS {
        "macos" => "macOS",
        "windows" => "Windows",
        "linux" => "Linux",
        other => other,
    };
    format!(
        "{os} · {} · {}",
        std::env::consts::ARCH,
        window_backend::build_profile(),
    )
}

pub fn initial_slogan_font() -> &'static str {
    if cfg!(any(target_os = "macos", target_os = "windows")) {
        "Georgia"
    } else {
        "DejaVu Serif"
    }
}

fn pick_slogan_font<'a>(installed_families: impl IntoIterator<Item = &'a str>) -> String {
    let installed: Vec<&str> = installed_families.into_iter().collect();
    for &candidate in SLOGAN_SERIF_CANDIDATES {
        if let Some(&matched) = installed
            .iter()
            .find(|name| name.eq_ignore_ascii_case(candidate))
        {
            return matched.to_owned();
        }
    }
    initial_slogan_font().to_owned()
}

/// 从已加载的系统字体中挑选一款可用的衬线字体用于关于页 Slogan。
pub fn preferred_slogan_font() -> String {
    if cfg!(any(target_os = "macos", target_os = "windows")) {
        return initial_slogan_font().to_owned();
    }
    let db = fonts::system();
    pick_slogan_font(
        db.faces()
            .flat_map(|face| face.families.iter().map(|(name, _)| name.as_str())),
    )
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
    format!(
        "版本：{}\n档位：{}\n系统：{os}\n架构：{}，{} 核（缩略图线程 {}）\n缩略图调度：{}\n内存分配：{}\n窗口后端：{backend}\n渲染模式：{}\n{}\n",
        env!("CARGO_PKG_VERSION"),
        window_backend::build_profile(),
        std::env::consts::ARCH,
        std::thread::available_parallelism().map_or(0, |n| n.get()),
        thumbnails::worker_count(),
        browser::schedule_summary(),
        memory::allocator_name(),
        window_backend::renderer_mode(),
        font_line(),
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
    format!(
        "版本：{}\n档位：{}\n系统：{os}\n架构：{}，{} 核（缩略图线程 {}）\n缩略图调度：{}\n内存分配：{}\n窗口后端：{backend}\n渲染模式：{}\n{}\n",
        env!("CARGO_PKG_VERSION"),
        window_backend::build_profile(),
        std::env::consts::ARCH,
        std::thread::available_parallelism().map_or(0, |n| n.get()),
        thumbnails::worker_count(),
        browser::schedule_summary(),
        memory::allocator_name(),
        window_backend::renderer_mode(),
        font_line(),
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
    let cpu = std::fs::read_to_string("/proc/cpuinfo")
        .ok()
        .and_then(|s| parse_cpu_model(&s))
        .unwrap_or_else(|| "未知".into());
    let mem = std::fs::read_to_string("/proc/meminfo")
        .ok()
        .and_then(|s| parse_meminfo_summary(&s))
        .unwrap_or_else(|| "未知".into());
    format!(
        "版本：{}\n档位：{}\n系统：{os}\n架构：{}，{} 核（缩略图线程 {}），CPU：{cpu}\n内存：{mem}\n缩略图调度：{}\nglibc：{}\n内存分配：{}\n会话：{}，DISPLAY={}，WAYLAND={}\n窗口后端：{backend}\n渲染模式：{}\nzenity：{}\n{}\n",
        env!("CARGO_PKG_VERSION"),
        window_backend::build_profile(),
        std::env::consts::ARCH,
        std::thread::available_parallelism().map_or(0, |n| n.get()),
        thumbnails::worker_count(),
        browser::schedule_summary(),
        run("getconf", &["GNU_LIBC_VERSION"]),
        memory::allocator_name(),
        var("XDG_SESSION_TYPE"),
        var("DISPLAY"),
        var("WAYLAND_DISPLAY"),
        window_backend::renderer_mode(),
        run("zenity", &["--version"]),
        font_line(),
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn summarizes_chinese_fonts_and_four_common_styles() {
        let summary = summarize_chinese_fonts([
            "Arial",
            "Helvetica",
            "SimSun",
            "SimSun",
            "PingFang SC",
            "华文仿宋",
        ]);
        assert_eq!(
            summary,
            "中文字体 3 个，常见四体：宋体 ✓ / 黑体 ✓ / 楷体 ✗ / 仿宋 ✓"
        );

        // 仅有仿宋时不应误判为有宋体。
        let fang_only = summarize_chinese_fonts(["仿宋_GB2312", "楷体"]);
        assert_eq!(
            fang_only,
            "中文字体 2 个，常见四体：宋体 ✗ / 黑体 ✗ / 楷体 ✓ / 仿宋 ✓"
        );
    }

    #[test]
    fn formats_about_architecture_and_picks_installed_serif_font() {
        let arch = about_architecture();
        assert!(arch.contains(std::env::consts::ARCH));
        assert!(arch.contains(window_backend::build_profile()));

        assert_eq!(
            pick_slogan_font(["Noto Sans", "Liberation Serif", "DejaVu Serif"]),
            "DejaVu Serif"
        );
        assert_eq!(
            pick_slogan_font(["Noto Sans", "georgia"]),
            "georgia"
        );
        assert_eq!(pick_slogan_font(["Only Sans"]), initial_slogan_font());
    }

    #[test]
    fn parses_linux_cpu_meminfo_and_patches_diagnostic_batch() {
        assert_eq!(
            parse_cpu_model("processor\t: 0\nHardware\t: Phytium D2000/8\n").as_deref(),
            Some("Phytium D2000/8")
        );
        assert_eq!(
            parse_meminfo_summary("MemTotal:       16384000 kB\nMemAvailable:   8192000 kB\n")
                .as_deref(),
            Some("总计 15.62 GB，可用 7.81 GB")
        );
        let mut log = DiagnosticLog::default();
        log.set_environment("env".into());
        log.push_batch(7, "首屏完成，末帧绘制 测量中…".into());
        assert!(log.patch_batch(7, "，末帧绘制 测量中…", "，末帧绘制 23 ms"));
        assert!(log.format().contains("首屏完成，末帧绘制 23 ms"));
    }
}
