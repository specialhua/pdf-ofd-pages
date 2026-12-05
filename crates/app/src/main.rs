#![cfg_attr(
    all(target_os = "windows", not(debug_assertions)),
    windows_subsystem = "windows"
)]
//! PDF 与 OFD 的预览和页面提取。

mod browser;
mod document;
mod extract;
mod fonts;
mod grid;
mod ofd_subset;
mod pages;
mod report;
mod screen_preview;
mod thumbnails;
mod window_backend;

use document::{Document, PageImage, PreviewSize};
use pages::{ExportPage, Rotation};
use slint::{ComponentHandle, Image, Rgba8Pixel, SharedPixelBuffer, Weak};
use std::collections::VecDeque;
use std::path::{Path, PathBuf};
use std::rc::Rc;
use std::sync::atomic::{AtomicI32, Ordering};
use std::sync::mpsc::{channel, Sender};
use std::sync::Arc;
use std::time::Instant;

slint::include_modules!();

const DPI: f32 = 144.0;
#[cfg(feature = "desktop")]
const PREVIEW_CACHE_LIMIT: usize = 8;
#[cfg(not(feature = "desktop"))]
const PREVIEW_CACHE_LIMIT: usize = 2;
#[cfg(feature = "desktop")]
const PREVIEW_CACHE_MAX_BYTES: usize = 24 * 1024 * 1024;
#[cfg(not(feature = "desktop"))]
const PREVIEW_CACHE_MAX_BYTES: usize = 12 * 1024 * 1024;

enum Job {
    Open(PathBuf),
    Preview(i32, usize, PreviewSize, i32, Rotation),
    Thumbnail(i32, usize, u32),
    Export(PathBuf, Vec<ExportPage>, ExportFormat),
}

#[derive(Clone, Copy)]
enum ExportFormat {
    Pdf,
    Ofd,
}

impl ExportFormat {
    fn extension(self) -> &'static str {
        match self {
            Self::Pdf => "pdf",
            Self::Ofd => "ofd",
        }
    }
}

fn main() {
    let started = Instant::now();
    let args: Vec<String> = std::env::args().skip(1).collect();
    if args.first().map(String::as_str) == Some("--selftest") {
        std::process::exit(selftest(&args[1..]));
    }
    if let Err(error) = run_gui(initial_file(&args), started) {
        eprintln!("无法启动界面：{error}");
        std::process::exit(1);
    }
}

fn initial_file(args: &[String]) -> Option<PathBuf> {
    // macOS 从访达启动 .app 时可能传入 -psn_* 进程序号参数
    args.iter()
        .find(|arg| !arg.starts_with("-psn_"))
        .map(PathBuf::from)
}

/// 不开窗口，逐个渲染首页。用法：--selftest 输出目录 文件...
fn selftest(args: &[String]) -> i32 {
    print!("{}", report::environment("无界面"));
    let Some((out, files)) = args.split_first() else {
        return 0;
    };
    let mut failed = 0;
    for (number, file) in files.iter().enumerate() {
        let started = Instant::now();
        let result = Document::open(Path::new(file)).and_then(|doc| {
            let page = doc.render(0, DPI)?;
            let elapsed = started.elapsed().as_millis();
            let target = Path::new(out).join(format!("{number}.png"));
            image::save_buffer(
                &target,
                &page.rgba,
                page.width,
                page.height,
                image::ColorType::Rgba8,
            )
            .map_err(|e| format!("无法写入 {}：{e}", target.display()))?;
            Ok((doc.page_count(), elapsed))
        });
        match result {
            Ok((count, ms)) => println!("成功 {file}：{count} 页，首页 {ms} ms → {number}.png"),
            Err(error) => {
                failed += 1;
                println!("失败 {file}：{error}");
            }
        }
    }
    i32::from(failed > 0)
}

fn run_gui(initial: Option<PathBuf>, started: Instant) -> Result<(), slint::PlatformError> {
    let backend = window_backend::select()?;
    let window = MainWindow::new()?;
    let (sender, receiver) = channel::<Job>();
    let weak = window.as_weak();
    let active_revision = Arc::new(AtomicI32::new(0));
    let thumbnail_pool = thumbnails::start(&weak, &active_revision);
    std::thread::spawn(move || {
        let environment = report::environment(backend);
        let mut log = String::new();
        show_report(&weak, &environment);
        let mut current: Option<(Document, PathBuf)> = None;
        let mut revision = 0i32;
        let mut previews = VecDeque::new();
        for job in receiver {
            let begin = Instant::now();
            match job {
                Job::Open(path) => match Document::open(&path) {
                    Ok(doc) => {
                        let name = path
                            .file_name()
                            .unwrap_or_default()
                            .to_string_lossy()
                            .into_owned();
                        let count = doc.page_count();
                        let is_ofd = matches!(doc, Document::Ofd(..));
                        let ratios = doc.page_ratios();
                        current = Some((doc, path));
                        revision = revision.wrapping_add(1);
                        active_revision.store(revision, Ordering::Relaxed);
                        previews.clear();

                        log += &format!(
                            "\n{name}\n打开 {count} 页：{} ms",
                            begin.elapsed().as_millis()
                        );
                        let report = write_report(&log, &environment);
                        let _ = weak.upgrade_in_event_loop(move |window| {
                            window.invoke_document_opened(
                                revision,
                                Rc::new(slint::VecModel::from(ratios)).into(),
                                is_ofd,
                            );
                            window.set_file_name(name.into());
                            window.set_page_ranges("".into());
                            window.set_selected_count(0);
                            window.invoke_reset_thumbnail_scroll();
                            window.set_page_count(count as i32);
                            window.set_source_page_count(count as i32);
                            window.set_can_undo(false);
                            window.set_can_redo(false);
                            window.set_pages_modified(false);
                            window.set_is_ofd(is_ofd);
                            window.set_report(report.into());
                            window.set_status("".into());
                            window.set_busy(false);
                            window.invoke_thumbnail_window_changed();
                        });
                    }
                    Err(error) => {
                        let _ = weak.upgrade_in_event_loop(move |window| {
                            window.set_status(error.into());
                            window.set_busy(false);
                        });
                    }
                },
                Job::Preview(request_revision, index, size, hover_id, rotation) => {
                    let page = current
                        .as_ref()
                        .filter(|_| revision == request_revision)
                        .ok_or_else(|| "文档已切换".to_owned())
                        .and_then(|(doc, _)| preview(&mut previews, doc, index, size, rotation));
                    let error = match &page {
                        Ok(pixels) => {
                            let count = current
                                .as_ref()
                                .map(|(doc, _)| doc.page_count())
                                .unwrap_or_default();
                            log += &format!(
                                "\n预览第 {}/{count} 页：{} ms，{}×{} px（可用 {}×{} px）",
                                index + 1,
                                begin.elapsed().as_millis(),
                                pixels.width(),
                                pixels.height(),
                                size.width,
                                size.height,
                            );
                            String::new()
                        }
                        Err(error) => {
                            log += &format!("\n{error}");
                            error.clone()
                        }
                    };
                    let report = write_report(&log, &environment);
                    let _ = weak.upgrade_in_event_loop(move |window| {
                        window.set_report(report.into());
                        window.invoke_preview_ready(
                            request_revision,
                            index as i32,
                            hover_id,
                            page.map(Image::from_rgba8).unwrap_or_default(),
                            error.into(),
                        );
                    });
                }
                Job::Thumbnail(request_revision, index, edge) => {
                    let current = current.as_ref().filter(|_| revision == request_revision);
                    if let Some((doc, _)) = current {
                        if let Ok(dpi) = doc.thumbnail_dpi(index, edge) {
                            let source = match doc {
                                Document::Pdf(pdf) => thumbnails::Source::Pdf(Arc::clone(pdf)),
                                Document::Ofd(ofd, _) => thumbnails::Source::Ofd(Arc::clone(ofd)),
                            };
                            if thumbnail_pool
                                .send(thumbnails::Task {
                                    revision,
                                    index,
                                    source,
                                    dpi,
                                })
                                .is_ok()
                            {
                                continue;
                            }
                        }
                    }
                    thumbnails::complete(&weak, request_revision, index, None, begin);
                }
                Job::Export(output, pages, format) => {
                    let result = current
                        .as_ref()
                        .ok_or_else(|| "没有打开的文件".to_owned())
                        .and_then(|(doc, source)| match format {
                            ExportFormat::Pdf => extract::save_pdf(doc, source, &output, &pages),
                            ExportFormat::Ofd => extract::save_ofd(doc, source, &output, &pages),
                        });
                    let status = match result {
                        Ok(()) => format!("已导出 {} 页：{}", pages.len(), output.display()),
                        Err(error) => error,
                    };
                    let _ = weak.upgrade_in_event_loop(move |window| {
                        window.set_status(status.into());
                        window.set_busy(false);
                    });
                }
            }
        }
    });

    connect(&window, &sender);
    if let Some(path) = initial {
        window.set_busy(true);
        let _ = sender.send(Job::Open(path));
    }
    window.window().set_maximized(true);
    window.show()?;
    eprintln!("窗口创建用时 {} ms", started.elapsed().as_millis());
    slint::run_event_loop()
}

fn connect(window: &MainWindow, sender: &Sender<Job>) {
    let browser = browser::Browser::connect(window, sender.clone());
    let open = sender.clone();
    let weak = window.as_weak();
    window.on_open(move || {
        let Some(window) = weak.upgrade() else { return };
        window.set_busy(true);
        let open = open.clone();
        let weak = weak.clone();
        let picked = rfd::AsyncFileDialog::new()
            .add_filter("PDF / OFD", &["pdf", "ofd", "PDF", "OFD"])
            .pick_file();
        let _ = slint::spawn_local(async move {
            let path = picked.await.map(|file| file.path().to_owned());
            if let Some(window) = weak.upgrade() {
                window.set_busy(false);
                if let Some(path) = path {
                    submit(&window, &open, Job::Open(path));
                }
            }
        });
    });

    let export = sender.clone();
    let weak = window.as_weak();
    window.on_export_selection(move |as_ofd| {
        let Some(window) = weak.upgrade() else { return };
        let format = if as_ofd {
            ExportFormat::Ofd
        } else {
            ExportFormat::Pdf
        };
        let pages = match browser.export_pages(&window) {
            Ok(pages) => pages,
            Err(error) => {
                window.set_status(error.into());
                return;
            }
        };
        window.set_busy(true);
        let export = export.clone();
        let weak = weak.clone();
        let filename = window.get_file_name();
        let stem = Path::new(filename.as_str())
            .file_stem()
            .unwrap_or_default()
            .to_string_lossy();
        let extension = format.extension();
        let suffix = if window.get_pages_modified() {
            "整理"
        } else {
            "提取"
        };
        let picked = rfd::AsyncFileDialog::new()
            .add_filter(extension.to_ascii_uppercase(), &[extension])
            .set_file_name(format!("{stem}_{suffix}.{extension}"))
            .save_file();
        let _ = slint::spawn_local(async move {
            let path = picked.await.map(|file| file.path().to_owned());
            if let Some(window) = weak.upgrade() {
                window.set_busy(false);
                if let Some(mut path) = path {
                    if path.extension().is_none() {
                        path.set_extension(extension);
                    }
                    submit(&window, &export, Job::Export(path, pages, format));
                }
            }
        });
    });
}

fn submit(window: &MainWindow, sender: &Sender<Job>, job: Job) {
    if sender.send(job).is_ok() {
        window.set_busy(true);
        window.set_status("正在处理…".into());
    } else {
        window.set_status("后台任务已退出，请重新启动程序".into());
    }
}

fn show_report(weak: &Weak<MainWindow>, text: &str) {
    let text = text.to_owned();
    let _ = weak.upgrade_in_event_loop(move |window| window.set_report(text.into()));
}

fn write_report(log: &str, environment: &str) -> String {
    let text = format!("{}\n\n{environment}", log.trim_start());
    let _ = std::fs::write(report::file(), &text);
    text
}

fn pixel_buffer(page: PageImage) -> SharedPixelBuffer<Rgba8Pixel> {
    SharedPixelBuffer::<Rgba8Pixel>::clone_from_slice(&page.rgba, page.width, page.height)
}

type CachedPreview = ((usize, u32), SharedPixelBuffer<Rgba8Pixel>);

fn preview(
    recent: &mut VecDeque<CachedPreview>,
    doc: &Document,
    index: usize,
    size: PreviewSize,
    rotation: Rotation,
) -> Result<SharedPixelBuffer<Rgba8Pixel>, String> {
    let fitted_size = if rotation.swaps_axes() {
        PreviewSize {
            width: size.height,
            height: size.width,
        }
    } else {
        size
    };
    let dpi = doc.preview_dpi(index, fitted_size)?;
    let key = (index, dpi.to_bits());
    let base = if let Some(position) = recent.iter().position(|(old, _)| *old == key) {
        let entry = recent.remove(position).unwrap();
        let buffer = entry.1.clone();
        recent.push_back(entry);
        buffer
    } else {
        let page = doc.render(index, dpi)?;
        let cacheable = page.rgba.len() <= PREVIEW_CACHE_MAX_BYTES;
        let buffer = pixel_buffer(page);
        if cacheable {
            if recent.len() >= PREVIEW_CACHE_LIMIT {
                recent.pop_front();
            }
            recent.push_back((key, buffer.clone()));
        }
        buffer
    };
    Ok(rotate_pixel_buffer(&base, rotation))
}

fn rotate_pixel_buffer<T: Copy + Default>(
    src: &SharedPixelBuffer<T>,
    rotation: Rotation,
) -> SharedPixelBuffer<T> {
    if rotation == Rotation::Deg0 {
        return src.clone();
    }
    let w = src.width() as usize;
    let h = src.height() as usize;
    let pixels = src.as_slice();
    match rotation {
        Rotation::Deg0 => src.clone(),
        Rotation::Deg90 => {
            let mut out = SharedPixelBuffer::<T>::new(h as u32, w as u32);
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
            let mut out = SharedPixelBuffer::<T>::new(w as u32, h as u32);
            let dst = out.make_mut_slice();
            let total = w * h;
            for (i, &px) in pixels.iter().enumerate() {
                dst[total - 1 - i] = px;
            }
            out
        }
        Rotation::Deg270 => {
            let mut out = SharedPixelBuffer::<T>::new(h as u32, w as u32);
            let dst = out.make_mut_slice();
            for y in 0..h {
                let row = y * w;
                for x in 0..w {
                    dst[(w - 1 - x) * h + y] = pixels[row + x];
                }
            }
            out
        }
    }
}

#[cfg(test)]
mod tests {
    use super::initial_file;
    use std::path::PathBuf;

    #[test]
    fn skips_macos_process_serial_number_argument() {
        let args = vec!["-psn_0_12345".into(), "demo.ofd".into()];
        assert_eq!(initial_file(&args), Some(PathBuf::from("demo.ofd")));
        assert_eq!(initial_file(&["-psn_0_12345".into()]), None);
    }
}
