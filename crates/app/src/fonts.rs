//! 为没有内嵌字体的 PDF 找替代字体：先按名称找系统字体，再用自带的思源字体。

use hayro::hayro_interpret::font::{FallbackFontQuery, FontData, FontQuery};
use hayro::hayro_interpret::InterpreterSettings;
use std::collections::HashMap;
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

fn system_font_cache() -> &'static RwLock<HashMap<fontdb::ID, (FontData, u32)>> {
    static CACHE: OnceLock<RwLock<HashMap<fontdb::ID, (FontData, u32)>>> = OnceLock::new();
    CACHE.get_or_init(|| RwLock::new(HashMap::new()))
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
    if let Ok(cache) = system_font_cache().read() {
        if let Some((data, index)) = cache.get(&id) {
            return Some((Arc::clone(data), *index));
        }
    }
    let loaded = db.with_face_data(id, |data, index| (Arc::new(data.to_vec()) as FontData, index))?;
    if let Ok(mut cache) = system_font_cache().write() {
        cache.insert(id, (Arc::clone(&loaded.0), loaded.1));
    }
    Some(loaded)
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
