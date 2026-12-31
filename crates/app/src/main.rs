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
#[cfg(target_os = "macos")]
mod macos_open;
mod memory;
mod ofd_seal;
mod ofd_subset;
mod pages;
mod perf;
mod report;
mod screen_preview;
mod thumb_codec;
mod thumbnails;
mod window_backend;

use document::{Document, PreviewMode, PreviewSize};
use hayro::RenderCache;
use ofd_subset::OfdExportMetadata;
use pages::{format_ranges, ExportPage, Rotation};
use report::DiagnosticLog;
use slint::{ComponentHandle, Image, Rgb8Pixel, SharedPixelBuffer, Timer, TimerMode, Weak};
use std::cell::RefCell;
use std::collections::VecDeque;
use std::path::{Path, PathBuf};
use std::rc::Rc;
use std::sync::atomic::{AtomicI32, Ordering};
use std::sync::mpsc::{channel, Receiver, Sender};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

slint::include_modules!();

const DPI: f32 = 144.0;
const PREVIEW_CACHE_LIMIT: usize = 2;
/// 悬停大图缓存**总字节**上限（非单张上限）。
#[cfg(feature = "desktop")]
const PREVIEW_CACHE_MAX_BYTES: usize = 24 * 1024 * 1024;
#[cfg(not(feature = "desktop"))]
const PREVIEW_CACHE_MAX_BYTES: usize = 16 * 1024 * 1024;
const REPO_URL: &str = "https://github.com/specialhua/pdf-ofd-pages";

enum Job {
    Open(PathBuf),
    Preview(i32, usize, PreviewSize, i32, Rotation, PreviewMode),
    Thumbnail(i32, usize, u32, Instant),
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
    memory::init();
    let started = Instant::now();
    perf::init(started);
    let args: Vec<String> = std::env::args().skip(1).collect();
    if args.first().map(String::as_str) == Some("--selftest") {
        std::process::exit(selftest(&args[1..]));
    }
    if args.first().map(String::as_str) == Some("--bench") {
        std::process::exit(bench(&args[1..]));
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

fn print_render_timings(doc: &Document, stage: &str) {
    if let Document::Ofd(session) = doc {
        if let Some(t) = session.take_render_timings() {
            let ms = |duration: Duration| duration.as_secs_f64() * 1000.0;
            println!(
                "  {stage}_worker_sum_ms: svg_build={:.2} fontdb_clone={:.2} embedded_fonts={:.2} tree_from_str={:.2} resvg_render={:.2} | cache hits={} misses={} bypasses={} fast_img={} svg_kb={:.1}",
                ms(t.svg_build), ms(t.fontdb_clone), ms(t.embedded_fonts), ms(t.parse_tree), ms(t.rasterize),
                t.hits, t.misses, t.bypasses, t.fast_image_hits, t.svg_bytes as f64 / 1024.0,
            );
        }
    }
}

/// 面向用户体验指标的无界面发布版基准测试：
/// 用法：`--bench 文件 [--edge 576] [--runs 2] [--workers N] [--export-pdf 路径]`
fn bench(args: &[String]) -> i32 {
    let Some(file) = args.first() else {
        eprintln!("用法：--bench 文件 [--edge 576] [--runs 2] [--workers N] [--export-pdf 路径]");
        return 1;
    };
    let mut edge: u32 = 576;
    let mut runs: usize = 2;
    let mut workers: usize = thumbnails::worker_count();
    let mut export_pdf: Option<PathBuf> = None;
    let mut i = 1;
    while i < args.len() {
        match args[i].as_str() {
            "--edge" if i + 1 < args.len() => {
                edge = args[i + 1].parse().unwrap_or(edge);
                i += 2;
            }
            "--runs" if i + 1 < args.len() => {
                runs = args[i + 1].parse().unwrap_or(runs).max(1);
                i += 2;
            }
            "--workers" if i + 1 < args.len() => {
                workers = args[i + 1].parse().unwrap_or(workers).max(1);
                i += 2;
            }
            "--export-pdf" if i + 1 < args.len() => {
                export_pdf = Some(PathBuf::from(&args[i + 1]));
                i += 2;
            }
            _ => i += 1,
        }
    }

    let env_t0 = Instant::now();
    let _env = report::environment("无界面");
    let _slogan = report::preferred_slogan_font();
    let startup_env_ms = env_t0.elapsed().as_secs_f64() * 1000.0;
    println!(
        "=== bench: {file} (profile={}, edge={edge}px, workers={workers}, runs={runs}) ===",
        window_backend::build_profile()
    );
    println!("cold_env_report_and_fonts_ms = {startup_env_ms:.1}");

    let path = Path::new(file);
    for run in 1..=runs {
        let open_t0 = Instant::now();
        let (doc, timings) = match Document::open_timed(path) {
            Ok(res) => res,
            Err(err) => {
                eprintln!("打开失败：{err}");
                return 1;
            }
        };
        let meta_t0 = Instant::now();
        let meta = doc.ofd_export_metadata();
        let meta_ms = meta_t0.elapsed().as_secs_f64() * 1000.0;
        let ratios = doc.page_ratios();
        let to_grid_ms = open_t0.elapsed().as_secs_f64() * 1000.0;
        let count = doc.page_count();
        let first_screen = count.min(12);

        if run == 1 {
            if let Some(ref pdf_out) = export_pdf {
                if let Document::Ofd(ref session) = doc {
                    match session.document().to_pdf() {
                        Ok(bytes) => {
                            if let Err(err) = std::fs::write(pdf_out, &bytes) {
                                eprintln!("写出对照 PDF 失败：{err}");
                            } else {
                                println!("exported_control_pdf = {} ({} bytes)", pdf_out.display(), bytes.len());
                            }
                        }
                        Err(err) => eprintln!("OFD 转对照 PDF 失败：{err}"),
                    }
                }
            }
        }

        // 并发渲染首屏（最多 12 页），统计首张完成、首屏全部完成与逐页耗时
        let next_page = Arc::new(std::sync::atomic::AtomicUsize::new(0));
        if let Document::Ofd(session) = &doc {
            session.enable_render_timing();
        }
        let render_t0 = Instant::now();
        let doc_arc = Arc::new(doc);

        let mut handles = Vec::with_capacity(workers);
        for _ in 0..workers {
            let next_page = Arc::clone(&next_page);
            let doc_arc = Arc::clone(&doc_arc);
            handles.push(std::thread::spawn(move || {
                let cache = RenderCache::new();
                let mut completed = Vec::new();
                loop {
                    let idx = next_page.fetch_add(1, Ordering::Relaxed);
                    if idx >= first_screen {
                        break;
                    }
                    let t = Instant::now();
                    match doc_arc.thumbnail_dpi(idx, edge)
                        .and_then(|dpi| doc_arc.render_rgb8(idx, dpi, &cache))
                    {
                        Ok(_) => completed.push((idx, t.elapsed(), open_t0.elapsed())),
                        Err(error) => eprintln!("第 {} 页缩略图失败：{error}", idx + 1),
                    }
                }
                completed
            }));
        }
        let mut completed = Vec::new();
        let mut worker_failed = false;
        for handle in handles {
            match handle.join() {
                Ok(pages) => completed.extend(pages),
                Err(_) => worker_failed = true,
            }
        }
        let tiles_wall_ms = render_t0.elapsed().as_secs_f64() * 1000.0;
        println!("run#{run}: tiles_ok={}/{first_screen}", completed.len());
        if worker_failed || completed.is_empty() || completed.len() != first_screen {
            eprintln!("run#{run} 无效：首屏未成功完成（worker_failed={worker_failed}）");
            return 1;
        }
        let ready_times = completed.iter().map(|(_, _, ready)| *ready);
        let to_first_tile_ms = ready_times.clone().min().unwrap().as_secs_f64() * 1000.0;
        let to_first_screen_ms = ready_times.max().unwrap().as_secs_f64() * 1000.0;
        let mut times: Vec<_> = completed.into_iter()
            .map(|(idx, elapsed, _)| (idx, elapsed.as_secs_f64() * 1000.0)).collect();
        print_render_timings(&doc_arc, "thumbnail");
        times.sort_by_key(|&(idx, _)| idx);
        let mut sorted_ms: Vec<f64> = times.iter().map(|&(_, ms)| ms).collect();
        sorted_ms.sort_by(|a, b| a.total_cmp(b));
        let median_ms = sorted_ms.get(sorted_ms.len() / 2).copied().unwrap_or(0.0);

        // 单独测一次悬停大图（1600x1200），区分渲染与 RGB8 转换
        let hover_size = PreviewSize {
            width: 1600,
            height: 1200,
        };
        let (hover_render_ms, hover_rgb8_ms, hover_dims) = match doc_arc
            .preview_dpi(0, hover_size)
            .and_then(|dpi| doc_arc.render_timed_split(0, dpi))
        {
            Ok(result) => result,
            Err(error) => {
                eprintln!("run#{run} 悬停预览失败：{error}");
                return 1;
            }
        };
        print_render_timings(&doc_arc, "hover");

        let stamps = meta.as_ref().map_or(0, |m| m.stamped_source_pages.len());
        let session_stats = match doc_arc.as_ref() {
            Document::Ofd(session) => {
                let s = session.stats();
                format!(
                    " | session_stats(pages_scans={}, src_xml={}, page_res={})",
                    s.pages_scans, s.source_xml_parses, s.page_res_parses
                )
            }
            Document::Pdf(_) => String::new(),
        };
        println!(
            "run#{run}: pages={count} (ratios={}, stamps={stamps}) | open_io={:.1}ms pages_parse={:.1}ms meta={:.1}ms => to_grid={to_grid_ms:.1}ms | first_tile={to_first_tile_ms:.1}ms first_screen({first_screen}p)={to_first_screen_ms:.1}ms (tiles_wall={tiles_wall_ms:.1}ms, median_tile={median_ms:.1}ms) | hover_p1({}x{}): render={hover_render_ms:.1}ms rgb8={hover_rgb8_ms:.1}ms{session_stats}",
            ratios.len(),
            timings.open_io_ms,
            timings.pages_parse_ms,
            meta_ms,
            hover_dims.0,
            hover_dims.1,
        );
        let per_page: Vec<String> = times
            .iter()
            .map(|(idx, ms)| format!("p{}={ms:.1}", idx + 1))
            .collect();
        println!("  per_page_ms: {}", per_page.join(" "));
    }
    0
}

fn run_gui(initial: Option<PathBuf>, started: Instant) -> Result<(), slint::PlatformError> {
    let backend = window_backend::select()?;
    let window = MainWindow::new()?;
    window.set_is_macos(cfg!(target_os = "macos"));
    window.set_about_version(env!("CARGO_PKG_VERSION").into());
    window.set_about_architecture(report::about_architecture().into());
    window.set_about_repo_url(REPO_URL.into());
    window.set_about_slogan_font(report::initial_slogan_font().into());
    let (sender, receiver) = channel::<Job>();
    let weak = window.as_weak();
    let active_revision = Arc::new(AtomicI32::new(0));
    let viewport = Arc::new(thumbnails::ViewportTracker::default());
    let telemetry = Arc::new(thumbnails::ThumbTelemetry::default());
    let current_dir: Arc<Mutex<Option<PathBuf>>> = Arc::new(Mutex::new(None));
    let worker_dir = Arc::clone(&current_dir);
    let ofd_meta: Arc<Mutex<Option<OfdExportMetadata>>> = Arc::new(Mutex::new(None));
    let worker_ofd_meta = Arc::clone(&ofd_meta);
    let export_outcomes: Arc<Mutex<VecDeque<ExportOutcome>>> =
        Arc::new(Mutex::new(VecDeque::new()));
    let worker_export_outcomes = Arc::clone(&export_outcomes);
    let thumbnail_pool = thumbnails::start(&weak, &active_revision, &viewport, &telemetry);
    let diagnostics = Arc::new(Mutex::new(DiagnosticLog::default()));
    let worker_telemetry = Arc::clone(&telemetry);
    let worker_diagnostics = Arc::clone(&diagnostics);
    {
        let diagnostics = Arc::clone(&diagnostics);
        let weak = weak.clone();
        std::thread::spawn(move || {
            perf::log("env_report_start", backend);
            let environment = report::environment(backend);
            let slogan_font = report::preferred_slogan_font();
            perf::log("env_report_done", &format!("slogan_font={slogan_font}"));
            let report_text = {
                let mut log = diagnostics.lock().unwrap();
                log.set_environment(environment);
                log.format()
            };
            let _ = weak.upgrade_in_event_loop(move |window| {
                window.set_about_slogan_font(slogan_font.into());
                window.set_report(report_text.into());
            });
        });
    }
    std::thread::spawn(move || {
        let mut revision = 0i32;
        let mut next_doc: Option<(Document, PathBuf)> = None;
        loop {
            if let Some((doc, path)) = next_doc.take() {
                match run_document_session(
                    &doc,
                    &path,
                    &mut revision,
                    &active_revision,
                    &thumbnail_pool,
                    &worker_telemetry,
                    &receiver,
                    &weak,
                    &worker_diagnostics,
                    &worker_dir,
                    &worker_ofd_meta,
                    &worker_export_outcomes,
                ) {
                    SessionEnd::Switch(opened) => {
                        drop(doc);
                        drop(path);
                        memory::trim();
                        next_doc = Some(opened);
                    }
                    SessionEnd::Disconnected => break,
                }
                continue;
            }
            let Ok(job) = receiver.recv() else { break };
            let begin = Instant::now();
            match job {
                Job::Open(path) => {
                    if let Some(opened) = open_document(
                        path,
                        &mut revision,
                        &active_revision,
                        &thumbnail_pool,
                        &worker_telemetry,
                        &weak,
                        &worker_diagnostics,
                        &worker_dir,
                        &worker_ofd_meta,
                        begin,
                    ) {
                        next_doc = Some(opened);
                    }
                }
                Job::Preview(request_revision, index, _size, hover_id, _rotation, _) => {
                    let error = "文档已切换".to_owned();
                    let report = push_diagnostic(&worker_diagnostics, error.clone());
                    let _ = weak.upgrade_in_event_loop(move |window| {
                        window.set_report(report.into());
                        window.invoke_preview_ready(
                            request_revision,
                            index as i32,
                            hover_id,
                            Image::default(),
                            error.into(),
                        );
                    });
                }
                Job::Thumbnail(request_revision, index, _edge, _enqueued_at) => {
                    thumbnails::complete(&weak, request_revision, index, None, begin, false);
                }
                Job::Export(..) => {
                    if let Ok(mut guard) = worker_export_outcomes.lock() {
                        guard.push_back(ExportOutcome {
                            revision,
                            succeeded: false,
                            pages: Vec::new(),
                        });
                    }
                    let _ = weak.upgrade_in_event_loop(move |window| {
                        window.set_status_error(true);
                        window.set_status("没有打开的文件".into());
                        window.set_busy(false);
                        window.invoke_export_finished();
                    });
                }
            }
        }
    });

    #[cfg_attr(not(target_os = "macos"), allow(unused_variables))]
    let browser = connect(
        &window,
        &sender,
        viewport,
        telemetry,
        diagnostics,
        current_dir,
        ofd_meta,
        export_outcomes,
    );
    #[cfg(target_os = "macos")]
    let _macos_open_guard = {
        let open_browser = Rc::clone(&browser);
        let open_weak = window.as_weak();
        macos_open::install(move |path| {
            let open_browser = Rc::clone(&open_browser);
            let open_weak = open_weak.clone();
            let _ = slint::spawn_local(async move {
                if let Some(window) = open_weak.upgrade() {
                    let _ = window.show();
                    open_browser.request_open_path(path);
                }
            });
        })
    };
    if let Some(path) = initial {
        window.set_busy(true);
        let _ = sender.send(Job::Open(path));
    }
    window.window().set_maximized(true);
    window.show()?;
    eprintln!("窗口创建用时 {} ms", started.elapsed().as_millis());
    slint::run_event_loop()
}

struct PendingOfdExport {
    pages: Vec<ExportPage>,
    suffix: String,
}

struct ExportOutcome {
    revision: i32,
    succeeded: bool,
    pages: Vec<ExportPage>,
}

#[allow(clippy::too_many_arguments)]
fn connect(
    window: &MainWindow,
    sender: &Sender<Job>,
    viewport: Arc<thumbnails::ViewportTracker>,
    telemetry: Arc<thumbnails::ThumbTelemetry>,
    diagnostics: Arc<Mutex<DiagnosticLog>>,
    current_dir: Arc<Mutex<Option<PathBuf>>>,
    ofd_meta: Arc<Mutex<Option<OfdExportMetadata>>>,
    export_outcomes: Arc<Mutex<VecDeque<ExportOutcome>>>,
) -> Rc<browser::Browser> {
    let browser = browser::Browser::connect_with_viewport(
        window,
        sender.clone(),
        viewport,
        telemetry,
        diagnostics,
    );
    let pending_ofd_export: Rc<RefCell<Option<PendingOfdExport>>> = Rc::new(RefCell::new(None));
    let open = sender.clone();
    browser.set_open_picker(move |window| {
        launch_open_file_dialog(window, &open);
    });

    let open_browser = Rc::clone(&browser);
    window.on_open(move || {
        open_browser.request_open_picker();
    });

    let finished_browser = Rc::clone(&browser);
    window.on_export_finished(move || {
        let drained: Vec<_> = export_outcomes
            .lock()
            .map(|mut queue| queue.drain(..).collect())
            .unwrap_or_default();
        for outcome in drained {
            finished_browser.finish_export(outcome.revision, outcome.succeeded, &outcome.pages);
        }
    });

    let export = sender.clone();
    let weak = window.as_weak();
    let export_dir = Arc::clone(&current_dir);
    let export_meta = Arc::clone(&ofd_meta);
    let pending = Rc::clone(&pending_ofd_export);
    let export_browser = Rc::clone(&browser);
    window.on_export_selection(move |as_ofd| {
        let Some(window) = weak.upgrade() else { return };
        let format = if as_ofd {
            ExportFormat::Ofd
        } else {
            ExportFormat::Pdf
        };
        let pages = match export_browser.export_pages(&window) {
            Ok(pages) => pages,
            Err(error) => {
                export_browser.cancel_pending_export();
                window.set_status_error(true);
                window.set_status(error.into());
                return;
            }
        };
        // 导出所选页时把页码写进默认文件名（如「合同_第3-9,12页」），事后看文件名就知道内容。
        let suffix = match export_browser.export_name_hint() {
            Some(ranges) => format!("第{ranges}页"),
            None if window.get_pages_modified() => "整理".to_owned(),
            None => "提取".to_owned(),
        };
        if as_ofd {
            if let Some(meta) = export_meta.lock().ok().and_then(|m| m.clone()) {
                if meta.needs_confirmation() {
                    let (changes, pages_note, has_selected_stamps) =
                        build_ofd_confirm_prompt(&meta, &pages);
                    *pending.borrow_mut() = Some(PendingOfdExport { pages, suffix });
                    window.set_ofd_confirm_changes(changes.into());
                    window.set_ofd_confirm_pages_note(pages_note.into());
                    window.set_ofd_confirm_has_selected_stamps(has_selected_stamps);
                    window.set_ofd_confirm_visible(true);
                    return;
                }
            }
        }
        launch_export_save_dialog(
            &window,
            &export,
            &export_dir,
            &export_browser,
            pages,
            suffix,
            format,
        );
    });

    let export = sender.clone();
    let weak = window.as_weak();
    let export_dir = Arc::clone(&current_dir);
    let pending = Rc::clone(&pending_ofd_export);
    let ofd_browser = Rc::clone(&browser);
    window.on_confirm_export_ofd(move || {
        let Some(window) = weak.upgrade() else { return };
        window.set_ofd_confirm_visible(false);
        if let Some(PendingOfdExport { pages, suffix }) = pending.borrow_mut().take() {
            launch_export_save_dialog(
                &window,
                &export,
                &export_dir,
                &ofd_browser,
                pages,
                suffix,
                ExportFormat::Ofd,
            );
        }
    });

    let export = sender.clone();
    let weak = window.as_weak();
    let export_dir = Arc::clone(&current_dir);
    let pending = Rc::clone(&pending_ofd_export);
    let pdf_browser = Rc::clone(&browser);
    window.on_confirm_export_pdf_instead(move || {
        let Some(window) = weak.upgrade() else { return };
        window.set_ofd_confirm_visible(false);
        if let Some(PendingOfdExport { pages, suffix }) = pending.borrow_mut().take() {
            launch_export_save_dialog(
                &window,
                &export,
                &export_dir,
                &pdf_browser,
                pages,
                suffix,
                ExportFormat::Pdf,
            );
        }
    });

    let weak = window.as_weak();
    let pending = Rc::clone(&pending_ofd_export);
    let cancel_browser = Rc::clone(&browser);
    window.on_cancel_export_confirm(move || {
        pending.borrow_mut().take();
        cancel_browser.cancel_pending_export();
        if let Some(window) = weak.upgrade() {
            window.set_ofd_confirm_visible(false);
        }
    });

    let weak = window.as_weak();
    window.on_export_diagnostics(move || {
        let Some(window) = weak.upgrade() else { return };
        let content = build_diagnostics_export(
            window.get_thumbnail_report().as_str(),
            window.get_report().as_str(),
        );
        if content.trim().is_empty() {
            window.set_status_error(false);
            window.set_status("暂无可导出的诊断信息".into());
            return;
        }
        window.set_busy(true);
        let weak = weak.clone();
        // 与打开/导出共用 rfd 异步保存框，兼顾 Windows / macOS / Linux / UOS。
        let picked = rfd::AsyncFileDialog::new()
            .add_filter("TXT", &["txt"])
            .set_file_name("pdf-ofd-pages-report.txt")
            .save_file();
        let _ = slint::spawn_local(async move {
            let path = picked.await.map(|file| file.path().to_owned());
            if let Some(window) = weak.upgrade() {
                window.set_busy(false);
                if let Some(mut path) = path {
                    if path.extension().is_none() {
                        path.set_extension("txt");
                    }
                    match std::fs::write(&path, content) {
                        Ok(()) => {
                            window.set_status_error(false);
                            window.set_status(format!("已保存诊断报告：{}", path.display()).into())
                        }
                        Err(error) => {
                            window.set_status_error(true);
                            window.set_status(format!("无法保存诊断报告：{error}").into())
                        }
                    }
                }
            }
        });
    });

    let weak = window.as_weak();
    let copied_reset_timer = Rc::new(Timer::default());
    window.on_repo_url_copied(move || {
        let Some(window) = weak.upgrade() else { return };
        window.set_about_repo_copied(true);
        window.set_status_error(false);
        window.set_status("已复制项目地址到剪贴板".into());
        let weak = weak.clone();
        copied_reset_timer.start(TimerMode::SingleShot, Duration::from_millis(1800), move || {
            if let Some(window) = weak.upgrade() {
                window.set_about_repo_copied(false);
            }
        });
    });

    let weak = window.as_weak();
    window.on_repo_url_open_failed(move |url| {
        if let Some(window) = weak.upgrade() {
            window.set_status_error(true);
            window.set_status(format!("无法打开浏览器，请手动访问 {url}").into());
        }
    });

    browser
}

fn launch_open_file_dialog(window: &MainWindow, open: &Sender<Job>) {
    window.set_busy(true);
    let open = open.clone();
    let weak = window.as_weak();
    let picked = rfd::AsyncFileDialog::new()
        .add_filter("PDF / OFD", &["pdf", "ofd", "PDF", "OFD"])
        .pick_file();
    let _ = slint::spawn_local(async move {
        let path = picked.await.map(|file| file.path().to_owned());
        if let Some(window) = weak.upgrade() {
            window.set_busy(false);
            if let Some(path) = path {
                let _ = submit(&window, &open, Job::Open(path));
            }
        }
    });
}

fn launch_export_save_dialog(
    window: &MainWindow,
    export: &Sender<Job>,
    current_dir: &Mutex<Option<PathBuf>>,
    browser: &Rc<browser::Browser>,
    pages: Vec<ExportPage>,
    suffix: String,
    format: ExportFormat,
) {
    window.set_busy(true);
    let export = export.clone();
    let weak = window.as_weak();
    let browser = Rc::clone(browser);
    let filename = window.get_file_name();
    let stem = Path::new(filename.as_str())
        .file_stem()
        .unwrap_or_default()
        .to_string_lossy();
    let extension = format.extension();
    let mut dialog = rfd::AsyncFileDialog::new()
        .add_filter(extension.to_ascii_uppercase(), &[extension])
        .set_file_name(format!("{stem}_{suffix}.{extension}"));
    if let Some(dir) = current_dir.lock().ok().and_then(|d| d.clone()) {
        dialog = dialog.set_directory(dir);
    }
    let picked = dialog.save_file();
    let _ = slint::spawn_local(async move {
        let path = picked.await.map(|file| file.path().to_owned());
        if let Some(window) = weak.upgrade() {
            window.set_busy(false);
            if let Some(mut path) = path {
                if path.extension().is_none() {
                    path.set_extension(extension);
                }
                if !submit(&window, &export, Job::Export(path, pages, format)) {
                    browser.cancel_pending_export();
                }
            } else {
                browser.cancel_pending_export();
            }
        }
    });
}

fn build_ofd_confirm_prompt(
    meta: &OfdExportMetadata,
    pages: &[ExportPage],
) -> (String, String, bool) {
    let mut items = Vec::new();
    if meta.has_signatures || !meta.stamped_source_pages.is_empty() {
        items.push(
            "• 移除原电子签名：新文件不再具备原电子签章验签效力；所选页印章将固化为静态图片外观",
        );
    }
    if meta.has_versions {
        items.push("• 移除历史版本（Versions）：仅保留当前最新版本内容");
    }
    if meta.has_integrity_manifest {
        items.push("• 移除完整性清单（OFDEntries.xml）");
    }
    if meta.has_stripped_extensions {
        items.push("• 移除自定义标引或扩展节点（CustomTags / Extensions 等）");
    }
    let changes = items.join("\n");

    let mut new_stamped = Vec::new();
    let mut src_stamped = Vec::new();
    for (idx, page) in pages.iter().enumerate() {
        if meta.stamped_source_pages.contains(&page.source_page) {
            new_stamped.push((idx + 1) as u32);
            src_stamped.push(page.source_page);
        }
    }

    let (pages_note, has_selected_stamps) = if !new_stamped.is_empty() {
        let new_list = format_ranges(&new_stamped, "、", "–");
        let detail = if new_stamped == src_stamped {
            format!("第 {new_list} 页")
        } else {
            let src_list = format_ranges(&src_stamped, "、", "–");
            format!("新文件第 {new_list} 页（对应原第 {src_list} 页）")
        };
        (
            format!(
                "本次导出包含签章页：{detail}。导出后请重点打开这些页面，检查印章显示与新 OFD 文件完整性。"
            ),
            true,
        )
    } else if !meta.stamped_source_pages.is_empty() {
        let all_stamps: Vec<u32> = meta.stamped_source_pages.iter().copied().collect();
        let all_list = format_ranges(&all_stamps, "、", "–");
        (
            format!(
                "本次导出的页面不含签章页（原文档签章位于第 {all_list} 页），但新文件仍会移除原电子签名等结构信息，导出后请检查新 OFD 文件完整性。"
            ),
            false,
        )
    } else {
        (
            "导出后请使用 OFD 阅读器打开新文件，核对页面显示与内容完整性。".into(),
            false,
        )
    };

    (changes, pages_note, has_selected_stamps)
}

fn build_diagnostics_export(thumbnail_report: &str, report: &str) -> String {
    if thumbnail_report.trim().is_empty() {
        report.to_owned()
    } else if report.trim().is_empty() {
        format!("{thumbnail_report}\n")
    } else {
        format!("{thumbnail_report}\n\n{report}")
    }
}

fn submit(window: &MainWindow, sender: &Sender<Job>, job: Job) -> bool {
    if sender.send(job).is_ok() {
        window.set_busy(true);
        window.set_status_error(false);
        window.set_status("正在处理…".into());
        true
    } else {
        window.set_status_error(true);
        window.set_status("后台任务已退出，请重新启动程序".into());
        false
    }
}

fn push_diagnostic(diagnostics: &Mutex<DiagnosticLog>, entry: String) -> String {
    let mut log = diagnostics.lock().unwrap();
    log.push(entry);
    log.format()
}

fn push_diagnostics(
    diagnostics: &Mutex<DiagnosticLog>,
    first: String,
    extra: impl IntoIterator<Item = String>,
) -> String {
    let mut log = diagnostics.lock().unwrap();
    log.push(first);
    for entry in extra {
        log.push(entry);
    }
    log.format()
}

struct PreviewCache {
    entries: VecDeque<((usize, u32), SharedPixelBuffer<Rgb8Pixel>)>,
    max_entries: usize,
    max_bytes: usize,
    bytes: usize,
}

impl PreviewCache {
    fn new(max_entries: usize, max_bytes: usize) -> Self {
        Self {
            entries: VecDeque::new(),
            max_entries,
            max_bytes,
            bytes: 0,
        }
    }

    fn get(&mut self, key: (usize, u32)) -> Option<SharedPixelBuffer<Rgb8Pixel>> {
        let pos = self.entries.iter().position(|(old, _)| *old == key)?;
        let entry = self.entries.remove(pos).unwrap();
        let buffer = entry.1.clone();
        self.entries.push_back(entry);
        Some(buffer)
    }

    fn insert(&mut self, key: (usize, u32), buffer: SharedPixelBuffer<Rgb8Pixel>) {
        let entry_bytes = buffer.as_bytes().len();
        if self.max_entries == 0 || entry_bytes > self.max_bytes {
            return;
        }
        if let Some(pos) = self.entries.iter().position(|(old, _)| *old == key) {
            let removed = self.entries.remove(pos).unwrap();
            self.bytes = self.bytes.saturating_sub(removed.1.as_bytes().len());
        }
        while self.entries.len() >= self.max_entries || self.bytes + entry_bytes > self.max_bytes {
            let Some((_, oldest)) = self.entries.pop_front() else {
                break;
            };
            self.bytes = self.bytes.saturating_sub(oldest.as_bytes().len());
        }
        self.bytes += entry_bytes;
        self.entries.push_back((key, buffer));
    }
}

enum SessionEnd {
    Switch((Document, PathBuf)),
    Disconnected,
}

#[allow(clippy::too_many_arguments)]
fn open_document(
    path: PathBuf,
    revision: &mut i32,
    active_revision: &AtomicI32,
    thumbnail_pool: &thumbnails::Pool,
    telemetry: &thumbnails::ThumbTelemetry,
    weak: &Weak<MainWindow>,
    diagnostics: &Mutex<DiagnosticLog>,
    current_dir: &Mutex<Option<PathBuf>>,
    ofd_meta: &Mutex<Option<OfdExportMetadata>>,
    begin: Instant,
) -> Option<(Document, PathBuf)> {
    perf::log("open_job_received", &path.display().to_string());
    let file_size = std::fs::metadata(&path).map(|m| m.len()).ok();
    match Document::open_timed(&path) {
        Ok((doc, timings)) => {
            if let Ok(mut guard) = current_dir.lock() {
                *guard = path
                    .parent()
                    .filter(|p| !p.as_os_str().is_empty())
                    .map(Path::to_path_buf);
            }
            let meta_t0 = Instant::now();
            let meta = doc.ofd_export_metadata();
            let meta_ms = meta_t0.elapsed().as_secs_f64() * 1000.0;
            let ofd_profile = doc.ofd_package_profile();
            let stamped_pages: Vec<i32> = meta
                .as_ref()
                .map(|m| {
                    m.stamped_source_pages
                        .iter()
                        .map(|&p| p as i32)
                        .collect()
                })
                .unwrap_or_default();
            if let Ok(mut guard) = ofd_meta.lock() {
                *guard = meta;
            }
            let name = path
                .file_name()
                .unwrap_or_default()
                .to_string_lossy()
                .into_owned();
            let count = doc.page_count();
            let is_ofd = matches!(doc, Document::Ofd(..));
            let ratios = doc.page_ratios();
            *revision = revision.wrapping_add(1);
            let current_rev = *revision;
            let thumb_source = match &doc {
                Document::Pdf(pdf) => thumbnails::Source::Pdf(Arc::clone(pdf)),
                Document::Ofd(session) => thumbnails::Source::Ofd(Arc::clone(session)),
            };
            telemetry.set_active_document(current_rev, thumb_source, thumbnail_pool.clone());
            telemetry.discard_stale(current_rev);
            perf::mark_open_started(current_rev, begin);
            perf::log(
                "doc_open_done",
                &format!(
                    "rev={current_rev} pages={count} open_io={:.1}ms pages_parse={:.1}ms meta={meta_ms:.1}ms total={}ms",
                    timings.open_io_ms,
                    timings.pages_parse_ms,
                    begin.elapsed().as_millis()
                ),
            );
            active_revision.store(current_rev, Ordering::Relaxed);
            thumbnail_pool.discard_stale(current_rev);

            let size_label = file_size
                .map(|b| format!("{}，", report::format_bytes(b)))
                .unwrap_or_default();
            let kind_label = if is_ofd { "OFD" } else { "PDF" };
            let open_detail = if is_ofd {
                format!(
                    "打开耗时：{} ms（读包 {:.0} ms，建索引 {:.0} ms，签章元数据 {:.0} ms）",
                    begin.elapsed().as_millis(),
                    timings.open_io_ms,
                    timings.pages_parse_ms,
                    meta_ms,
                )
            } else {
                format!("打开耗时：{} ms", begin.elapsed().as_millis())
            };
            let profile_line = ofd_profile
                .map(|p| {
                    let avg_xml = p
                        .page_xml_total_bytes
                        .checked_div(p.page_xml_count as u64)
                        .unwrap_or(0);
                    format!(
                        "\nOFD 包特征：条目 {} 个（解压 {}），内嵌字体 {} 个（{}），图片 {} 个（{}），页面 XML 平均 {} / 最大 {}，签章页 {} 页",
                        p.entry_count,
                        report::format_bytes(p.unpacked_bytes),
                        p.font_count,
                        report::format_bytes(p.font_bytes),
                        p.image_count,
                        report::format_bytes(p.image_bytes),
                        report::format_bytes(avg_xml),
                        report::format_bytes(p.page_xml_max_bytes),
                        stamped_pages.len(),
                    )
                })
                .unwrap_or_default();
            let report = push_diagnostic(
                diagnostics,
                format!("{name}（{size_label}{count} 页，{kind_label}）\n{open_detail}{profile_line}"),
            );
            let _ = weak.upgrade_in_event_loop(move |window| {
                window.invoke_document_opened(
                    current_rev,
                    Rc::new(slint::VecModel::from(ratios)).into(),
                    is_ofd,
                );
                if !stamped_pages.is_empty() {
                    window.invoke_set_stamped_pages(
                        Rc::new(slint::VecModel::from(stamped_pages)).into(),
                    );
                }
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
                window.set_status_error(false);
                window.set_status("".into());
                window.set_busy(false);
                window.invoke_thumbnail_window_changed();
            });
            Some((doc, path))
        }
        Err(error) => {
            let report = push_diagnostic(diagnostics, error.clone());
            let _ = weak.upgrade_in_event_loop(move |window| {
                window.set_report(report.into());
                window.set_status_error(true);
                window.set_status(error.into());
                window.set_busy(false);
            });
            None
        }
    }
}

/// 在当前文档作用域内运行后台循环，切换文档时自动释放预览缓存并归还堆空闲页。
#[allow(clippy::too_many_arguments)]
fn run_document_session(
    doc: &Document,
    source: &Path,
    revision: &mut i32,
    active_revision: &AtomicI32,
    thumbnail_pool: &thumbnails::Pool,
    telemetry: &thumbnails::ThumbTelemetry,
    receiver: &Receiver<Job>,
    weak: &Weak<MainWindow>,
    diagnostics: &Mutex<DiagnosticLog>,
    current_dir: &Mutex<Option<PathBuf>>,
    ofd_meta: &Mutex<Option<OfdExportMetadata>>,
    export_outcomes: &Mutex<VecDeque<ExportOutcome>>,
) -> SessionEnd {
    let mut previews = PreviewCache::new(PREVIEW_CACHE_LIMIT, PREVIEW_CACHE_MAX_BYTES);

    loop {
        let Ok(job) = receiver.recv() else {
            return SessionEnd::Disconnected;
        };
        let begin = Instant::now();
        match job {
            Job::Open(path) => {
                if let Some(opened) = open_document(
                    path,
                    revision,
                    active_revision,
                    thumbnail_pool,
                    telemetry,
                    weak,
                    diagnostics,
                    current_dir,
                    ofd_meta,
                    begin,
                ) {
                    return SessionEnd::Switch(opened);
                }
            }
            Job::Preview(request_revision, index, size, hover_id, rotation, mode) => {
                let page = if *revision == request_revision {
                    preview(&mut previews, doc, index, size, rotation, mode)
                } else {
                    Err("文档已切换".to_owned())
                };
                // 高分辨率大图渲染产生较大临时字形/光栅缓冲，渲染完即刻归还空闲页。
                memory::trim();
                let mode_label = match mode {
                    PreviewMode::Hover => "悬停",
                    PreviewMode::Detail => "放大",
                };
                let (report, error, image) = match page {
                    Ok(out) => {
                        let detail = if out.cache_hit {
                            format!(
                                "预览第 {}/{} 页（{mode_label}，命中缓存）：{} ms，{}×{} px @{:.0}dpi（可用 {}×{} px）",
                                index + 1,
                                doc.page_count(),
                                begin.elapsed().as_millis(),
                                out.pixels.width(),
                                out.pixels.height(),
                                out.dpi,
                                size.width,
                                size.height,
                            )
                        } else {
                            let ofd_part = match out.ofd_timings {
                                Some(t) => {
                                    let sub = t.svg_build
                                        + t.fontdb_clone
                                        + t.embedded_fonts
                                        + t.parse_tree
                                        + t.rasterize;
                                    let other_ms = (out.engine_dur.as_secs_f64() * 1000.0
                                        - sub.as_secs_f64() * 1000.0)
                                        .max(0.0);
                                    let fast = if t.fast_image_hits > 0 { " 快图直渲" } else { "" };
                                    format!(
                                        " [svg {:.0}, fontdb {:.0}, 嵌字 {:.0}, 建树 {:.0}, 栅格 {:.0}, 其它 {other_ms:.0}{fast} | cache h={} m={} b={}]",
                                        t.svg_build.as_secs_f64() * 1000.0,
                                        t.fontdb_clone.as_secs_f64() * 1000.0,
                                        t.embedded_fonts.as_secs_f64() * 1000.0,
                                        t.parse_tree.as_secs_f64() * 1000.0,
                                        t.rasterize.as_secs_f64() * 1000.0,
                                        t.hits,
                                        t.misses,
                                        t.bypasses,
                                    )
                                }
                                None => String::new(),
                            };
                            let rot_part = if out.rotate_dur.as_millis() > 0 {
                                format!("，旋转 {} ms", out.rotate_dur.as_millis())
                            } else {
                                String::new()
                            };
                            format!(
                                "预览第 {}/{} 页（{mode_label}）：{} ms（引擎 {} ms{ofd_part}，rgb8 {} ms{rot_part}），{}×{} px @{:.0}dpi（可用 {}×{} px）",
                                index + 1,
                                doc.page_count(),
                                begin.elapsed().as_millis(),
                                out.engine_dur.as_millis(),
                                out.rgb8_dur.as_millis(),
                                out.pixels.width(),
                                out.pixels.height(),
                                out.dpi,
                                size.width,
                                size.height,
                            )
                        };
                        (
                            push_diagnostic(diagnostics, detail),
                            String::new(),
                            Some(out.pixels),
                        )
                    }
                    Err(error) => (
                        push_diagnostic(diagnostics, error.clone()),
                        error,
                        None,
                    ),
                };
                let _ = weak.upgrade_in_event_loop(move |window| {
                    window.set_report(report.into());
                    window.invoke_preview_ready(
                        request_revision,
                        index as i32,
                        hover_id,
                        image.map(Image::from_rgb8).unwrap_or_default(),
                        error.into(),
                    );
                });
            }
            Job::Thumbnail(request_revision, index, edge, enqueued_at) => {
                if *revision == request_revision {
                    if let Ok(dpi) = doc.thumbnail_dpi(index, edge) {
                        let source = match doc {
                            Document::Pdf(pdf) => thumbnails::Source::Pdf(Arc::clone(pdf)),
                            Document::Ofd(session) => thumbnails::Source::Ofd(Arc::clone(session)),
                        };
                        if thumbnail_pool
                            .send(thumbnails::Task {
                                revision: *revision,
                                index,
                                source,
                                dpi,
                                enqueued_at,
                            })
                            .is_ok()
                        {
                            continue;
                        }
                    }
                }
                thumbnails::complete(weak, request_revision, index, None, begin, false);
            }
            Job::Export(output, pages, format) => {
                let (succeeded, is_error, status, warnings) = match format {
                    ExportFormat::Pdf => match extract::save_pdf(doc, source, &output, &pages) {
                        Ok(()) => (
                            true,
                            false,
                            format!("已导出 {} 页：{}", pages.len(), output.display()),
                            Vec::new(),
                        ),
                        Err(error) => (false, true, error, Vec::new()),
                    },
                    ExportFormat::Ofd => match extract::save_ofd(doc, source, &output, &pages) {
                        Ok(summary) => {
                            let is_warning = summary.has_warning();
                            let message = match summary.status_note() {
                                Some(note) => format!(
                                    "已导出 {} 页（{note}）：{}",
                                    pages.len(),
                                    output.display()
                                ),
                                None => {
                                    format!("已导出 {} 页：{}", pages.len(), output.display())
                                }
                            };
                            (true, is_warning, message, summary.reference_warnings)
                        }
                        Err(error) => (false, true, error, Vec::new()),
                    },
                };
                let current_rev = *revision;
                if let Ok(mut guard) = export_outcomes.lock() {
                    guard.push_back(ExportOutcome {
                        revision: current_rev,
                        succeeded,
                        pages,
                    });
                }
                // 导出阶段产生的 lopdf/ofdrw 临时对象树已释放，主动归还空闲堆页。
                memory::trim();
                let report = push_diagnostics(diagnostics, status.clone(), warnings);
                let _ = weak.upgrade_in_event_loop(move |window| {
                    window.set_report(report.into());
                    window.set_status_error(is_error);
                    window.set_status(status.into());
                    window.set_busy(false);
                    window.invoke_export_finished();
                });
            }
        }
    }
}

struct PreviewOutput {
    pixels: SharedPixelBuffer<Rgb8Pixel>,
    cache_hit: bool,
    dpi: f32,
    engine_dur: Duration,
    rgb8_dur: Duration,
    rotate_dur: Duration,
    ofd_timings: Option<ofdrw::RenderTimings>,
}

fn preview(
    recent: &mut PreviewCache,
    doc: &Document,
    index: usize,
    size: PreviewSize,
    rotation: Rotation,
    mode: PreviewMode,
) -> Result<PreviewOutput, String> {
    let fitted_size = if rotation.swaps_axes() {
        PreviewSize {
            width: size.height,
            height: size.width,
        }
    } else {
        size
    };
    let dpi = doc.fitted_dpi(index, fitted_size, mode)?;
    let key = (index, dpi.to_bits());
    let (base, cache_hit, engine_dur, rgb8_dur, ofd_timings) =
        if let Some(buffer) = recent.get(key) {
            (buffer, true, Duration::ZERO, Duration::ZERO, None)
        } else {
            // 大图预览字形/轮廓体量大且跨页命中率低，使用局部 RenderCache 渲染完即刻释放。
            let (rendered, ofd_timings) = match doc {
                Document::Pdf(pdf) => (
                    document::render_pdf_rgb8_timed(pdf, index, dpi, &RenderCache::new())?,
                    None,
                ),
                Document::Ofd(session) => {
                    let (rendered, timings) =
                        document::render_ofd_rgb8_profiled(session, index, dpi)?;
                    (rendered, Some(timings))
                }
            };
            if mode == PreviewMode::Hover {
                recent.insert(key, rendered.buffer.clone());
            }
            (
                rendered.buffer,
                false,
                rendered.engine_dur,
                rendered.rgb8_dur,
                ofd_timings,
            )
        };
    let t_rot = Instant::now();
    let pixels = rotate_pixel_buffer(&base, rotation);
    let rotate_dur = t_rot.elapsed();
    Ok(PreviewOutput {
        pixels,
        cache_hit,
        dpi,
        engine_dur,
        rgb8_dur,
        rotate_dur,
        ofd_timings,
    })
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
    use super::{build_ofd_confirm_prompt, initial_file, PreviewCache};
    use crate::ofd_subset::OfdExportMetadata;
    use crate::pages::{ExportPage, Rotation};
    use slint::{Rgb8Pixel, SharedPixelBuffer};
    use std::path::PathBuf;

    #[test]
    fn ofd_confirm_prompt_locates_stamped_pages_in_new_and_source_order() {
        let meta = OfdExportMetadata {
            has_signatures: true,
            has_versions: true,
            has_integrity_manifest: true,
            has_stripped_extensions: false,
            stamped_source_pages: [2, 5].into(),
        };

        let reordered = vec![
            ExportPage {
                source_page: 5,
                rotation: Rotation::Deg0,
            },
            ExportPage {
                source_page: 1,
                rotation: Rotation::Deg0,
            },
            ExportPage {
                source_page: 2,
                rotation: Rotation::Deg0,
            },
        ];
        let (changes, note, has_selected) = build_ofd_confirm_prompt(&meta, &reordered);
        assert!(has_selected);
        assert!(changes.contains("电子签名"));
        assert!(changes.contains("历史版本"));
        assert!(changes.contains("完整性清单"));
        assert!(note.contains("新文件第 1、3 页（对应原第 5、2 页）"));

        let unstamped_only = vec![ExportPage {
            source_page: 1,
            rotation: Rotation::Deg0,
        }];
        let (_, note2, has_selected2) = build_ofd_confirm_prompt(&meta, &unstamped_only);
        assert!(!has_selected2);
        assert!(note2.contains("不含签章页"));
        assert!(note2.contains("第 2、5 页"));
    }

    #[test]
    fn skips_macos_process_serial_number_argument() {
        let args = vec!["-psn_0_12345".into(), "demo.ofd".into()];
        assert_eq!(initial_file(&args), Some(PathBuf::from("demo.ofd")));
        assert_eq!(initial_file(&["-psn_0_12345".into()]), None);
    }

    #[test]
    fn preview_cache_enforces_total_byte_budget_and_lru() {
        // 每张 10x10 RGB8 = 300 字节；总预算 650 字节最多容纳 2 张。
        let mut cache = PreviewCache::new(4, 650);
        let mk = || SharedPixelBuffer::<Rgb8Pixel>::new(10, 10);
        cache.insert((0, 72), mk());
        cache.insert((1, 72), mk());
        assert_eq!(cache.entries.len(), 2);
        assert_eq!(cache.bytes, 600);

        // 访问第 0 页刷新 LRU，随后插入第 2 页应淘汰第 1 页而非第 0 页。
        assert!(cache.get((0, 72)).is_some());
        cache.insert((2, 72), mk());
        assert_eq!(cache.entries.len(), 2);
        assert!(cache.bytes <= 650);
        assert!(cache.get((0, 72)).is_some());
        assert!(cache.get((1, 72)).is_none());
        assert!(cache.get((2, 72)).is_some());
    }
}
