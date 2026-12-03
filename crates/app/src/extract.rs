use crate::document::Document;
use std::collections::BTreeSet;
use std::path::Path;

pub fn parse_pages(text: &str, count: usize) -> Result<BTreeSet<u32>, String> {
    let text = text.replace(['－', '—', '–', '~', '～'], "-");
    let text = text.split('-').map(str::trim).collect::<Vec<_>>().join("-");
    let mut pages = BTreeSet::new();
    for token in text
        .split(|c: char| c.is_whitespace() || matches!(c, ',' | '，' | '、' | ';' | '；'))
        .filter(|token| !token.is_empty())
    {
        let parse = |number: &str| {
            number
                .parse::<u32>()
                .map_err(|_| format!("无法识别页码「{token}」，示例：1-3,5"))
        };
        let (start, end) = match token.split_once('-') {
            Some((start, end)) => (parse(start)?, parse(end)?),
            None => {
                let page = parse(token)?;
                (page, page)
            }
        };
        if start.min(end) == 0 || start.max(end) as usize > count {
            return Err(format!("页码「{token}」超出范围，请输入 1 到 {count}"));
        }
        pages.extend(start.min(end)..=start.max(end));
    }
    if pages.is_empty() {
        return Err("请输入要提取的页码，示例：1-3,5".into());
    }
    Ok(pages)
}

pub fn save_pdf(
    doc: &Document,
    source: &Path,
    output: &Path,
    pages: &BTreeSet<u32>,
) -> Result<(), String> {
    check_destination(source, output)?;

    let mut pdf = doc.pdf_for_extraction()?;
    let original = pdf.get_pages();
    if original.len() != doc.page_count() || pages.iter().any(|page| !original.contains_key(page)) {
        return Err("预览与导出的页码不一致".into());
    }
    let removed: Vec<u32> = original
        .keys()
        .filter(|page| !pages.contains(page))
        .copied()
        .collect();
    if !removed.is_empty() {
        pdf.delete_pages(&removed);
        pdf.prune_objects();
    }
    let expected: Vec<_> = pages.iter().map(|page| original[page]).collect();
    if !pdf.page_iter().eq(expected) {
        return Err("无法生成所选页面".into());
    }

    let parent = output
        .parent()
        .filter(|p| !p.as_os_str().is_empty())
        .unwrap_or(Path::new("."));
    let write_error = |e| format!("无法写入 PDF：{e}");
    let mut temp = tempfile::NamedTempFile::new_in(parent).map_err(write_error)?;
    pdf.save_to(temp.as_file_mut())
        .map_err(|e| format!("无法生成 PDF：{e}"))?;
    temp.persist(output).map_err(|e| write_error(e.error))?;
    Ok(())
}

pub fn save_ofd(
    doc: &Document,
    source: &Path,
    output: &Path,
    pages: &BTreeSet<u32>,
) -> Result<(), String> {
    check_destination(source, output)?;
    let Document::Ofd(ofd, page_info) = doc else {
        return Err("当前文档无法导出为 OFD".into());
    };
    crate::ofd_subset::extract(ofd, page_info, pages)?
        .save(output)
        .map_err(|e| format!("无法写入 OFD：{e}"))
}

fn check_destination(source: &Path, output: &Path) -> Result<(), String> {
    if source == output
        || (output.exists()
            && same_file::is_same_file(source, output)
                .map_err(|error| format!("无法确认保存位置：{error}"))?)
    {
        return Err("请选择其他位置，避免覆盖原文件".into());
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sample_ofd() -> ofdrw::OfdDocument {
        let mut doc = ofdrw::OfdDocument::new();
        for width in [80.0, 100.0, 120.0] {
            doc.add_blank_page(width, 150.0).unwrap();
        }
        doc
    }

    #[test]
    fn page_ranges_are_sorted_deduplicated_and_checked() {
        assert_eq!(parse_pages("5，3 ～ 1、2", 5).unwrap(), [1, 2, 3, 5].into());
        for input in ["", "0", "3-6", "2-", "abc"] {
            assert!(parse_pages(input, 5).is_err(), "{input}");
        }
    }

    #[test]
    fn export_preserves_selected_page_geometry_for_both_source_formats() {
        let dir = tempfile::tempdir().unwrap();
        let sample = sample_ofd();
        let reference = dir.path().join("reference.pdf");
        let pdf = sample.to_pdf().unwrap();
        std::fs::write(&reference, &pdf).unwrap();
        let reference = Document::open(&reference).unwrap();
        for (name, bytes) in [
            ("sample.ofd", sample.to_bytes().unwrap()),
            ("sample.pdf", pdf),
        ] {
            let source = dir.path().join(name);
            let target = dir.path().join("selected.pdf");
            std::fs::write(&source, &bytes).unwrap();
            let doc = Document::open(&source).unwrap();
            let thumb = doc.thumbnail(0, 192).unwrap();
            assert!(thumb.width < thumb.height && (190..=192).contains(&thumb.height));
            let larger = doc.thumbnail(0, 512).unwrap();
            assert!((510..=512).contains(&larger.height));
            let dpi = doc
                .preview_dpi(
                    0,
                    crate::document::PreviewSize {
                        width: 800,
                        height: 1_500,
                    },
                )
                .unwrap();
            let preview = doc.render(0, dpi).unwrap();
            assert!((798..=801).contains(&preview.width));
            assert!((1498..=1501).contains(&preview.height));
            let pages = parse_pages("3,1", doc.page_count()).unwrap();
            save_pdf(&doc, &source, &target, &pages).unwrap();
            let output = Document::open(&target).unwrap();
            assert_eq!(output.page_count(), 2);
            for (index, selected) in [0, 2].into_iter().enumerate() {
                let actual = output.render(index, 72.0).unwrap();
                let expected = reference.render(selected, 72.0).unwrap();
                assert_eq!(
                    (actual.width, actual.height),
                    (expected.width, expected.height)
                );
            }
            assert_eq!(std::fs::read(&source).unwrap(), bytes);

            let alias = dir.path().join(format!("alias-{name}"));
            std::fs::hard_link(&source, &alias).unwrap();
            assert!(save_pdf(&doc, &source, &alias, &pages).is_err());
            assert_eq!(std::fs::read(&source).unwrap(), bytes);
        }
    }

    #[test]
    fn native_ofd_keeps_only_selected_page_and_its_image() {
        use image::ImageEncoder;
        let dir = tempfile::tempdir().unwrap();
        let source = dir.path().join("original.ofd");
        let target = dir.path().join("selected.ofd");
        let mut original = ofdrw::OfdDocument::new();
        for color in [[255, 0, 0], [0, 255, 0]] {
            let mut png = Vec::new();
            image::codecs::png::PngEncoder::new(&mut png)
                .write_image(&color, 1, 1, image::ExtendedColorType::Rgb8)
                .unwrap();
            original.add_image_page(&png, "PNG", 100.0, 150.0).unwrap();
        }
        original
            .promote_page_to_template(1, &[], "Background")
            .unwrap();
        original.save(&source).unwrap();
        let input = Document::open(&source).unwrap();
        let selected = [2].into();
        save_ofd(&input, &source, &target, &selected).unwrap();
        assert!(save_ofd(&input, &source, &source, &selected).is_err());
        let subset = ofdrw::OfdDocument::open(&target).unwrap();
        assert_eq!(subset.pages().unwrap().len(), 1);
        assert!(subset.entry("Doc_0/Res/Image_0.png").unwrap().is_none());
        assert!(subset
            .entry("Doc_0/Pages/Page_0/Content.xml")
            .unwrap()
            .is_none());
        assert_eq!(
            subset.page_rgba(0, 24.0).unwrap().pixels,
            original.page_rgba(1, 24.0).unwrap().pixels,
        );
    }

    #[test]
    fn native_ofd_can_extract_one_page_from_a_later_document_body() {
        let mut original = ofdrw::OfdDocument::new();
        original.add_blank_page(100.0, 150.0).unwrap();
        let body = original.append_document_body().unwrap();
        original.append_blank_page(body, 120.0, 150.0).unwrap();
        let pages = original.pages().unwrap();
        let subset = crate::ofd_subset::extract(&original, &pages, &[2].into()).unwrap();
        let actual = subset.pages().unwrap();
        assert_eq!(actual.len(), 1);
        assert_eq!(actual[0].path, pages[1].path);
        assert_eq!(actual[0].physical_box, pages[1].physical_box);
        assert!(subset.entry(&pages[0].path).unwrap().is_none());
    }

    #[test]
    fn native_ofd_preserves_attachments_and_their_links_in_retained_bodies() {
        let mut original = sample_ofd();
        original.add_attachment("附件.txt", b"keep this").unwrap();
        let body = original.append_document_body().unwrap();
        original.append_blank_page(body, 120.0, 150.0).unwrap();
        let mut original = ofdrw::OfdDocument::from_bytes(&original.to_bytes().unwrap()).unwrap();
        original
            .add_attachment_to_document(body, "other.txt", b"other body")
            .unwrap();
        let source_attachments = original.attachments().unwrap();
        original
            .add_attachment_link_annotation(
                1,
                &source_attachments[0].id,
                [1.0, 2.0, 5.0, 6.0],
                None,
            )
            .unwrap();
        let dir = tempfile::tempdir().unwrap();
        let source = dir.path().join("attached.ofd");
        let target = dir.path().join("selected.ofd");
        original.save(&source).unwrap();
        save_ofd(
            &Document::open(&source).unwrap(),
            &source,
            &target,
            &[2].into(),
        )
        .unwrap();
        let subset = ofdrw::OfdDocument::open(&target).unwrap();
        assert_eq!(subset.attachments().unwrap(), source_attachments[..1]);
        assert_eq!(subset.attachment_data(0).unwrap(), b"keep this");
        assert!(subset.entry(&source_attachments[1].path).unwrap().is_none());
        assert_eq!(subset.annotations().unwrap().len(), 1);
        assert!(subset.validate_references().unwrap().is_empty());
    }

    #[test]
    fn native_ofd_prunes_navigation_to_removed_pages_and_keeps_other_links() {
        let mut original = sample_ofd();
        let pages = original.pages().unwrap();
        let destination = |index: usize| ofdrw::DestinationInfo {
            page_id: pages[index].id.clone(),
            kind: "Fit".into(),
            left: None,
            top: None,
            right: None,
            bottom: None,
            zoom: None,
        };
        let kept = destination(0);
        let excluded = destination(1);
        original.add_bookmark(0, "kept", kept.clone()).unwrap();
        original
            .add_bookmark(0, "excluded", excluded.clone())
            .unwrap();
        let heading = original
            .add_outline(0, "heading", None, Some(excluded.clone()), true)
            .unwrap();
        original
            .add_outline(0, "child", Some(heading), Some(kept.clone()), true)
            .unwrap();
        original
            .add_outline(
                0,
                "removed child",
                Some(heading),
                Some(excluded.clone()),
                true,
            )
            .unwrap();

        let region = [1.0, 2.0, 5.0, 6.0];
        original
            .add_goto_link_annotation(0, excluded, region)
            .unwrap();
        original
            .add_bookmark_link_annotation(0, "excluded", region)
            .unwrap();
        original
            .add_bookmark_link_annotation(0, "kept", region)
            .unwrap();
        original
            .add_uri_link_annotation(0, "https://example.org", region)
            .unwrap();
        let info = original.annotations().unwrap();
        let path = &info[0].source_path;

        let subset = crate::ofd_subset::extract(&original, &pages, &[1].into()).unwrap();
        let bookmarks = subset.bookmarks().unwrap();
        assert_eq!(bookmarks.len(), 1);
        assert_eq!(bookmarks[0].name, "kept");
        let outline = subset.outlines().unwrap();
        assert_eq!(outline.len(), 2);
        assert_eq!(outline[0].title, "heading");
        assert!(outline[0].destination.is_none());
        assert_eq!(outline[1].parent_index, Some(0));
        assert_eq!(outline[1].destination.as_ref(), Some(&kept));
        let xml = std::str::from_utf8(subset.entry(path).unwrap().unwrap()).unwrap();
        assert!(!xml.contains("excluded"));
        assert_eq!(xml.matches("<ofd:Action ").count(), 2);
        assert!(xml.contains("https://example.org"));
    }
}
