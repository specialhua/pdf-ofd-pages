//! 统一的文档接口，界面不区分 PDF 和 OFD。

use crate::fonts;
use hayro::hayro_syntax::Pdf;
use hayro::vello_cpu::color::palette::css::WHITE;
use hayro::{PixmapSettings, RenderCache, RenderSettings};
use slint::{Rgb8Pixel, SharedPixelBuffer};
use std::fs::File;
use std::io::Read;
use std::path::Path;
use std::sync::Arc;

use std::time::{Duration, Instant};

/// 不透明 RGBA 像素（供 `--selftest` 与测试输出 PNG 使用）
pub struct PageImage {
    pub width: u32,
    pub height: u32,
    pub rgba: Vec<u8>,
}

/// 渲染结果及其引擎耗时与 RGBA→RGB8 转换耗时拆分。
pub struct RenderedRgb8 {
    pub buffer: SharedPixelBuffer<Rgb8Pixel>,
    pub engine_dur: Duration,
    pub rgb8_dur: Duration,
}

/// OFD 包轻量结构特征（纯内存条目统计，用于诊断不同 OFD 缩略图耗时差异）。
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct OfdPackageProfile {
    pub entry_count: usize,
    pub unpacked_bytes: u64,
    pub font_count: usize,
    pub font_bytes: u64,
    pub image_count: usize,
    pub image_bytes: u64,
    pub page_xml_count: usize,
    pub page_xml_total_bytes: u64,
    pub page_xml_max_bytes: u64,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct PreviewSize {
    pub width: u32,
    pub height: u32,
}

impl PreviewSize {
    pub fn from_logical(width: f32, height: f32, factor: f32) -> Self {
        Self {
            width: (width * factor).ceil().max(1.0) as u32,
            height: (height * factor).ceil().max(1.0) as u32,
        }
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub enum PreviewMode {
    Hover,
    Detail,
}

impl PreviewMode {
    pub fn limits(self) -> (f64, f64) {
        match self {
            Self::Hover => (3_000_000.0, 2560.0),
            Self::Detail if cfg!(feature = "desktop") => (9_000_000.0, 4096.0),
            Self::Detail => (4_500_000.0, 2880.0),
        }
    }
}

pub struct OpenTimings {
    pub open_io_ms: f64,
    pub pages_parse_ms: f64,
}

pub enum Document {
    Pdf(Arc<Pdf>),
    Ofd(Arc<ofdrw::OfdRenderSession>),
}

impl Document {
    /// 按文件内容判断格式，不看扩展名；PDF 优先以只读 `memmap2` 映射打开，避免整文件常驻堆内存。
    pub fn open(path: &Path) -> Result<Self, String> {
        Self::open_timed(path).map(|(doc, _)| doc)
    }

    pub fn open_timed(path: &Path) -> Result<(Self, OpenTimings), String> {
        let t0 = std::time::Instant::now();
        let mut file = File::open(path).map_err(|e| format!("无法读取文件：{e}"))?;
        let mut header = [0u8; 4];
        let read_len = file
            .read(&mut header)
            .map_err(|e| format!("无法读取文件：{e}"))?;
        if read_len >= 2 && &header[..2] == b"PK" {
            drop(file);
            let doc = ofdrw::OfdDocument::open(path).map_err(|e| format!("无法打开 OFD：{e}"))?;
            let open_io_ms = t0.elapsed().as_secs_f64() * 1000.0;
            let t_pages = std::time::Instant::now();
            let session = ofdrw::OfdRenderSession::new(Arc::new(doc))
                .map_err(|e| format!("无法读取 OFD 页面：{e}"))?;
            let pages_parse_ms = t_pages.elapsed().as_secs_f64() * 1000.0;
            Ok((
                Self::Ofd(Arc::new(session)),
                OpenTimings {
                    open_io_ms,
                    pages_parse_ms,
                },
            ))
        } else {
            // SAFETY: 映射对象仅作只读访问；空文件或不支持 mmap 的文件系统自动回退为整文件读取。
            let pdf = if let Ok(mmap) = unsafe { memmap2::Mmap::map(&file) } {
                Pdf::new(Arc::new(mmap))
            } else {
                drop(file);
                let data = std::fs::read(path).map_err(|e| format!("无法读取文件：{e}"))?;
                Pdf::new(data)
            };
            let pdf = pdf
                .map(|pdf| Self::Pdf(Arc::new(pdf)))
                .map_err(|e| format!("无法打开 PDF：{e:?}"))?;
            let open_io_ms = t0.elapsed().as_secs_f64() * 1000.0;
            Ok((
                pdf,
                OpenTimings {
                    open_io_ms,
                    pages_parse_ms: 0.0,
                },
            ))
        }
    }

    pub fn page_count(&self) -> usize {
        match self {
            Self::Pdf(pdf) => pdf.pages().len(),
            Self::Ofd(session) => session.pages().len(),
        }
    }

    pub fn ofd_export_metadata(&self) -> Option<crate::ofd_subset::OfdExportMetadata> {
        match self {
            Self::Pdf(_) => None,
            Self::Ofd(session) => Some(crate::ofd_subset::inspect(
                session.document(),
                session.pages(),
            )),
        }
    }

    pub fn ofd_package_profile(&self) -> Option<OfdPackageProfile> {
        let Self::Ofd(session) = self else {
            return None;
        };
        Some(inspect_ofd_package(session))
    }

    #[cfg(test)]
    pub fn thumbnail(&self, index: usize, edge: u32) -> Result<PageImage, String> {
        self.render(index, self.thumbnail_dpi(index, edge)?)
    }

    pub fn thumbnail_dpi(&self, index: usize, edge: u32) -> Result<f32, String> {
        self.fitted_dpi(
            index,
            PreviewSize {
                width: edge,
                height: edge,
            },
            PreviewMode::Detail,
        )
    }

    pub fn preview_dpi(&self, index: usize, size: PreviewSize) -> Result<f32, String> {
        self.fitted_dpi(index, size, PreviewMode::Hover)
    }

    pub fn page_ratios(&self) -> Vec<f32> {
        (0..self.page_count())
            .map(|index| match self.page_size(index) {
                Ok((width, height, _))
                    if width.is_finite() && height.is_finite() && width > 0.0 && height > 0.0 =>
                {
                    (height / width) as f32
                }
                _ => std::f32::consts::SQRT_2,
            })
            .collect()
    }

    fn page_size(&self, index: usize) -> Result<(f64, f64, f64), String> {
        Ok(match self {
            Self::Pdf(pdf) => {
                let page = pdf.pages().get(index).ok_or("页码超出范围")?;
                let (width, height) = page.render_dimensions();
                (width as f64, height as f64, 72.0)
            }
            Self::Ofd(session) => {
                let [_, _, width, height] = session
                    .pages()
                    .get(index)
                    .ok_or("页码超出范围")?
                    .physical_box
                    .ok_or("无法读取页面尺寸")?;
                (width, height, 25.4)
            }
        })
    }

    pub fn fitted_dpi(
        &self,
        index: usize,
        size: PreviewSize,
        mode: PreviewMode,
    ) -> Result<f32, String> {
        let (width, height, units_per_inch) = self.page_size(index)?;
        if !width.is_finite() || !height.is_finite() || width <= 0.0 || height <= 0.0 {
            return Err("页面尺寸无效".into());
        }
        // 精确预览仍按整页渲染，限制像素总量和极长页的单边尺寸。
        let (pixels, edge) = mode.limits();
        let scale = (f64::from(size.width) / width)
            .min(f64::from(size.height) / height)
            .min((pixels / (width * height)).sqrt())
            .min(edge / width.max(height))
            .min(1200.0 / units_per_inch);
        let dpi = scale * units_per_inch;
        if !dpi.is_finite() || dpi < 1.0 || width.min(height) * scale < 1.0 {
            return Err("页面尺寸超出预览渲染范围".into());
        }
        Ok(dpi as f32)
    }

    pub fn pdf_for_extraction(&self) -> Result<lopdf::Document, String> {
        let result = match self {
            Self::Pdf(pdf) => lopdf::Document::load_mem(pdf.data().as_ref()),
            Self::Ofd(session) => {
                let pdf = session
                    .document()
                    .to_pdf()
                    .map_err(|e| format!("OFD 转换失败：{e}"))?;
                lopdf::Document::load_mem(&pdf)
            }
        };
        result.map_err(|e| format!("无法读取用于提取的 PDF：{e}"))
    }

    pub fn render(&self, index: usize, dpi: f32) -> Result<PageImage, String> {
        match self {
            Self::Pdf(pdf) => render_pdf(pdf, index, dpi),
            Self::Ofd(session) => render_ofd(session, index, dpi),
        }
    }

    /// 直出白底不透明 RGB8 像素缓冲，省掉中间 `Vec<u8>` 拷贝并比 RGBA8 减少 25% 内存占用。
    pub fn render_rgb8<'a>(
        &'a self,
        index: usize,
        dpi: f32,
        cache: &RenderCache<'a>,
    ) -> Result<SharedPixelBuffer<Rgb8Pixel>, String> {
        self.render_rgb8_timed(index, dpi, cache)
            .map(|rendered| rendered.buffer)
    }

    pub fn render_rgb8_timed<'a>(
        &'a self,
        index: usize,
        dpi: f32,
        cache: &RenderCache<'a>,
    ) -> Result<RenderedRgb8, String> {
        match self {
            Self::Pdf(pdf) => render_pdf_rgb8_timed(pdf, index, dpi, cache),
            Self::Ofd(session) => render_ofd_rgb8_timed(session, index, dpi),
        }
    }

    /// 供 `--bench` 拆解单页渲染本身与 RGBA→RGB8 转换各自耗时。
    pub fn render_timed_split(
        &self,
        index: usize,
        dpi: f32,
    ) -> Result<(f64, f64, (u32, u32)), String> {
        let t0 = std::time::Instant::now();
        let page = self.render(index, dpi)?;
        let render_ms = t0.elapsed().as_secs_f64() * 1000.0;
        let t1 = std::time::Instant::now();
        let rgb = rgba_slice_to_rgb8_buffer(&page.rgba, page.width, page.height);
        let rgb8_ms = t1.elapsed().as_secs_f64() * 1000.0;
        Ok((render_ms, rgb8_ms, (rgb.width(), rgb.height())))
    }
}

pub fn render_pdf(pdf: &Pdf, index: usize, dpi: f32) -> Result<PageImage, String> {
    let page = pdf.pages().get(index).ok_or("页码超出范围")?;
    let scale = dpi / 72.0;
    let pixmap = hayro::render(
        page,
        &RenderCache::new(),
        fonts::interpreter_settings(),
        &RenderSettings::default(),
        &PixmapSettings {
            x_scale: scale,
            y_scale: scale,
            bg_color: WHITE,
        },
    );
    Ok(PageImage {
        width: pixmap.width().into(),
        height: pixmap.height().into(),
        // 白底不透明，预乘与否结果相同
        rgba: pixmap.data_as_u8_slice().to_vec(),
    })
}

pub fn render_pdf_rgb8_timed<'a>(
    pdf: &'a Pdf,
    index: usize,
    dpi: f32,
    cache: &RenderCache<'a>,
) -> Result<RenderedRgb8, String> {
    let page = pdf.pages().get(index).ok_or("页码超出范围")?;
    let scale = dpi / 72.0;
    let t0 = Instant::now();
    let pixmap = hayro::render(
        page,
        cache,
        fonts::interpreter_settings(),
        &RenderSettings::default(),
        &PixmapSettings {
            x_scale: scale,
            y_scale: scale,
            bg_color: WHITE,
        },
    );
    let engine_dur = t0.elapsed();
    let t1 = Instant::now();
    let buffer = rgba_slice_to_rgb8_buffer(
        pixmap.data_as_u8_slice(),
        pixmap.width().into(),
        pixmap.height().into(),
    );
    let rgb8_dur = t1.elapsed();
    Ok(RenderedRgb8 {
        buffer,
        engine_dur,
        rgb8_dur,
    })
}

pub fn render_ofd(
    session: &ofdrw::OfdRenderSession,
    index: usize,
    dpi: f32,
) -> Result<PageImage, String> {
    // 直接取白底像素，省掉 PNG 的压缩和解压。
    let page = session
        .page_rgba(index, dpi.into())
        .map_err(|e| format!("OFD 渲染失败：{e}"))?;
    Ok(PageImage {
        width: page.width,
        height: page.height,
        rgba: page.pixels,
    })
}

pub fn render_ofd_rgb8_timed(
    session: &ofdrw::OfdRenderSession,
    index: usize,
    dpi: f32,
) -> Result<RenderedRgb8, String> {
    let t0 = Instant::now();
    let page = session
        .page_rgba(index, dpi.into())
        .map_err(|e| format!("OFD 渲染失败：{e}"))?;
    let engine_dur = t0.elapsed();
    let t1 = Instant::now();
    let buffer = rgba_slice_to_rgb8_buffer(&page.pixels, page.width, page.height);
    let rgb8_dur = t1.elapsed();
    Ok(RenderedRgb8 {
        buffer,
        engine_dur,
        rgb8_dur,
    })
}

pub fn render_ofd_rgb8_profiled(
    session: &ofdrw::OfdRenderSession,
    index: usize,
    dpi: f32,
) -> Result<(RenderedRgb8, ofdrw::RenderTimings), String> {
    let t0 = Instant::now();
    let (page, timings) = session
        .page_rgba_profiled(index, dpi.into())
        .map_err(|e| format!("OFD 渲染失败：{e}"))?;
    let engine_dur = t0.elapsed();
    let t1 = Instant::now();
    let buffer = rgba_slice_to_rgb8_buffer(&page.pixels, page.width, page.height);
    let rgb8_dur = t1.elapsed();
    Ok((
        RenderedRgb8 {
            buffer,
            engine_dur,
            rgb8_dur,
        },
        timings,
    ))
}

fn inspect_ofd_package(session: &ofdrw::OfdRenderSession) -> OfdPackageProfile {
    let doc = session.document();
    let mut profile = OfdPackageProfile::default();
    for name in doc.entry_names() {
        profile.entry_count += 1;
        let len = doc
            .entry(name)
            .ok()
            .flatten()
            .map_or(0u64, |bytes| bytes.len() as u64);
        profile.unpacked_bytes = profile.unpacked_bytes.saturating_add(len);
        if let Some(ext) = Path::new(name).extension().and_then(|e| e.to_str()) {
            let ext = ext.to_ascii_lowercase();
            if matches!(
                ext.as_str(),
                "ttf" | "otf" | "ttc" | "cff" | "woff" | "woff2" | "pfb" | "pfa"
            ) {
                profile.font_count += 1;
                profile.font_bytes = profile.font_bytes.saturating_add(len);
            } else if matches!(
                ext.as_str(),
                "png"
                    | "jpg"
                    | "jpeg"
                    | "jb2"
                    | "jbig2"
                    | "tif"
                    | "tiff"
                    | "bmp"
                    | "gif"
                    | "webp"
                    | "svg"
                    | "jp2"
                    | "j2k"
            ) {
                profile.image_count += 1;
                profile.image_bytes = profile.image_bytes.saturating_add(len);
            }
        }
    }
    for page in session.pages() {
        if let Ok(Some(bytes)) = doc.entry(&page.path) {
            let len = bytes.len() as u64;
            profile.page_xml_count += 1;
            profile.page_xml_total_bytes = profile.page_xml_total_bytes.saturating_add(len);
            profile.page_xml_max_bytes = profile.page_xml_max_bytes.max(len);
        }
    }
    profile
}

fn rgba_slice_to_rgb8_buffer(
    rgba: &[u8],
    width: u32,
    height: u32,
) -> SharedPixelBuffer<Rgb8Pixel> {
    let mut rgb = SharedPixelBuffer::<Rgb8Pixel>::new(width, height);
    let (pixels, _) = rgba.as_chunks::<4>();
    for (target, source) in rgb.make_mut_slice().iter_mut().zip(pixels) {
        *target = Rgb8Pixel::new(source[0], source[1], source[2]);
    }
    rgb
}
