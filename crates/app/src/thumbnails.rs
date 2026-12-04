//! PDF 与 OFD 的缩略图统一在独立线程池并发渲染，避免悬停高清预览排在整批缩略图后面。

use crate::{document, MainWindow};
use hayro::hayro_syntax::Pdf;
use slint::{Image, Rgb8Pixel, SharedPixelBuffer, Weak};
use std::sync::{
    atomic::{AtomicI32, Ordering},
    mpsc::{channel, Sender},
    Arc, Mutex, OnceLock,
};
use std::time::Instant;

pub fn worker_count() -> usize {
    static COUNT: OnceLock<usize> = OnceLock::new();
    *COUNT.get_or_init(|| {
        let cores = std::thread::available_parallelism().map_or(4, |n| n.get());
        if cfg!(feature = "desktop") {
            cores.saturating_sub(1).clamp(2, 8)
        } else {
            cores.saturating_sub(1).clamp(1, 3)
        }
    })
}

pub enum Source {
    Pdf(Arc<Pdf>),
    Ofd(Arc<ofdrw::OfdDocument>),
}

pub struct Task {
    pub revision: i32,
    pub index: usize,
    pub source: Source,
    pub dpi: f32,
}

pub fn start(window: &Weak<MainWindow>, active_revision: &Arc<AtomicI32>) -> Sender<Task> {
    let (sender, receiver) = channel::<Task>();
    let receiver = Arc::new(Mutex::new(receiver));
    for _ in 0..worker_count() {
        let receiver = receiver.clone();
        let window = window.clone();
        let active_revision = active_revision.clone();
        std::thread::spawn(move || loop {
            let task = receiver.lock().unwrap().recv();
            let Ok(Task {
                revision,
                index,
                source,
                dpi,
            }) = task
            else {
                break;
            };
            let started = Instant::now();
            let page = (active_revision.load(Ordering::Relaxed) == revision)
                .then(|| match &source {
                    Source::Pdf(pdf) => document::render_pdf(pdf, index, dpi).ok(),
                    Source::Ofd(doc) => document::render_ofd(doc, index, dpi).ok(),
                })
                .flatten();
            complete(&window, revision, index, page, started);
        });
    }
    sender
}

pub fn complete(
    window: &Weak<MainWindow>,
    revision: i32,
    index: usize,
    page: Option<document::PageImage>,
    started: Instant,
) {
    let buffer = page.map(|page| {
        // 缩略图已经铺了白底，滚动时可直接绘制不透明像素。
        let mut rgb = SharedPixelBuffer::<Rgb8Pixel>::new(page.width, page.height);
        let (pixels, _) = page.rgba.as_chunks::<4>();
        for (target, source) in rgb.make_mut_slice().iter_mut().zip(pixels) {
            *target = Rgb8Pixel::new(source[0], source[1], source[2]);
        }
        rgb
    });
    let elapsed = started.elapsed().as_millis().min(i32::MAX as u128) as i32;
    let _ = window.upgrade_in_event_loop(move |window| {
        let loaded = buffer.is_some();
        window.invoke_thumbnail_ready(
            revision,
            index as i32,
            buffer.map(Image::from_rgb8).unwrap_or_default(),
            loaded,
            elapsed,
        );
    });
}
