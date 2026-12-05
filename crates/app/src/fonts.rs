//! 为没有内嵌字体的 PDF 找替代字体：先按名称找系统字体，再用自带的思源字体。
//!
//! 系统字体按**文件路径**去重并以只读内存映射（`memmap2`）加载，避免将巨型 `.ttc` 字体集
//! 整包拷贝进堆，或因同一 `.ttc` 下不同字重（不同 `fontdb::ID`）被重复拷贝多份。

use hayro::hayro_interpret::font::{FallbackFontQuery, FontData, FontQuery};
use hayro::hayro_interpret::InterpreterSettings;
use std::collections::HashMap;
use std::fs::File;
use std::path::{Path, PathBuf};
use std::sync::{Arc, OnceLock, RwLock};

static SANS: &[u8] = include_bytes!("../../../assets/fonts/NotoSansCJKsc-Regular.otf");
static SERIF: &[u8] = include_bytes!("../../../assets/fonts/NotoSerifCJKsc-Regular.otf");

pub fn system() -> &'static fontdb::Database {
    static DB: OnceLock<fontdb::Database> = OnceLock::new();
    DB.get_or_init(|| {
        let mut db = fontdb::Database::new();
        db.load_system_fonts();
        db
    })
}

fn system_font_file_cache() -> &'static RwLock<HashMap<PathBuf, FontData>> {
    static CACHE: OnceLock<RwLock<HashMap<PathBuf, FontData>>> = OnceLock::new();
    CACHE.get_or_init(|| RwLock::new(HashMap::new()))
}

fn load_file_cached(path: &Path) -> Option<FontData> {
    if let Ok(cache) = system_font_file_cache().read() {
        if let Some(data) = cache.get(path) {
            return Some(Arc::clone(data));
        }
    }
    let data = load_font_file(path)?;
    if let Ok(mut cache) = system_font_file_cache().write() {
        let entry = cache
            .entry(path.to_path_buf())
            .or_insert_with(|| Arc::clone(&data));
        return Some(Arc::clone(entry));
    }
    Some(data)
}

fn load_font_file(path: &Path) -> Option<FontData> {
    let file = File::open(path).ok()?;
    // 系统字体为只读静态资源；只读 mmap 让操作系统按需缺页加载用到的字形表并可随时回收干净页。
    // SAFETY: 映射对象仅作只读访问；若目标文件系统不支持 mmap 则回退为整文件读取。
    if let Ok(mmap) = unsafe { memmap2::Mmap::map(&file) } {
        return Some(Arc::new(mmap) as FontData);
    }
    std::fs::read(path).ok().map(|bytes| Arc::new(bytes) as FontData)
}

fn find_system(query: &FallbackFontQuery) -> Option<(FontData, u32)> {
    let names = [&query.font_family, &query.font_name, &query.post_script_name];
    let db = system();
    let weight = fontdb::Weight(if query.is_bold { 700 } else { 400 });
    let id = names.into_iter().flatten().find_map(|name| {
        // PDF 里的名字常带样式后缀，如 "SimSun,Bold"
        let family = name.split(',').next().unwrap_or(name).trim();
        db.query(&fontdb::Query {
            families: &[fontdb::Family::Name(family)],
            weight,
            ..Default::default()
        })
    })?;
    let face = db.face(id)?;
    let index = face.index;
    let data = match &face.source {
        fontdb::Source::Binary(data) | fontdb::Source::SharedFile(_, data) => Arc::clone(data),
        fontdb::Source::File(path) => load_file_cached(path)?,
    };
    Some((data, index))
}

fn bundled(query: &FallbackFontQuery) -> (FontData, u32) {
    static SANS_DATA: OnceLock<FontData> = OnceLock::new();
    static SERIF_DATA: OnceLock<FontData> = OnceLock::new();

    let names = [&query.font_family, &query.font_name, &query.post_script_name];
    let serif = query.is_serif
        || names.into_iter().flatten().any(|name| {
            let name = name.to_lowercase();
            ["song", "simsun", "宋", "fang", "仿", "kai", "楷"]
                .iter()
                .any(|key| name.contains(key))
        });
    let data = if serif {
        SERIF_DATA.get_or_init(|| Arc::new(SERIF))
    } else {
        SANS_DATA.get_or_init(|| Arc::new(SANS))
    };
    (Arc::clone(data), 0)
}

pub fn interpreter_settings() -> &'static InterpreterSettings {
    static SETTINGS: OnceLock<InterpreterSettings> = OnceLock::new();
    SETTINGS.get_or_init(|| InterpreterSettings {
        font_resolver: Arc::new(|query| match query {
            FontQuery::Standard(font) => Some(font.get_font_data()),
            FontQuery::Fallback(query) => find_system(query).or_else(|| {
                Some(if query.character_collection.is_some() {
                    bundled(query)
                } else {
                    query.pick_standard_font().get_font_data()
                })
            }),
        }),
        ..Default::default()
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn font_file_cache_deduplicates_same_path_across_queries() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("fake-collection.ttc");
        let payload = b"ttcf-shared-font-collection-payload";
        std::fs::write(&path, payload).unwrap();

        let first = load_file_cached(&path).expect("first load");
        let second = load_file_cached(&path).expect("second load");
        assert!(Arc::ptr_eq(&first, &second));
        assert_eq!((*first).as_ref(), payload);
    }
}
