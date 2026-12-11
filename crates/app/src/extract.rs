use crate::document::Document;
use crate::pages::{ExportPage, Rotation};
use lopdf::{Object, ObjectId};
use std::collections::{BTreeSet, HashSet};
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
    pages: &[ExportPage],
) -> Result<(), String> {
    check_destination(source, output)?;
    if pages.is_empty() {
        return Err("请选择要导出的页面".into());
    }

    // Fast path: extract, flatten any seals, and rotate only the selected OFD pages
    // before converting to PDF so large OFDs avoid converting unselected pages.
    if let Document::Ofd(session) = doc {
        if let Ok(subset) =
            crate::ofd_subset::extract_with_summary(session.document(), session.pages(), pages)
        {
            if subset.unflattened_stamps == 0 {
                let pdf_bytes = subset
                    .document
                    .to_pdf()
                    .map_err(|e| format!("OFD 转换 PDF 失败：{e}"))?;
                return write_bytes_atomically(output, &pdf_bytes, "无法写入 PDF");
            }
        }
    }

    let mut pdf = doc.pdf_for_extraction()?;
    let original = pdf.get_pages();
    if original.len() != doc.page_count()
        || pages
            .iter()
            .any(|page| !original.contains_key(&page.source_page))
    {
        return Err("预览与导出的页码不一致".into());
    }
    let mut selected_set = HashSet::with_capacity(pages.len());
    for page in pages {
        if !selected_set.insert(page.source_page) {
            return Err("导出列表包含重复页码".into());
        }
    }

    let expected: Vec<(ObjectId, Rotation)> = pages
        .iter()
        .map(|page| (original[&page.source_page], page.rotation))
        .collect();

    // Preserve inherited attributes (MediaBox, CropBox, Resources, Rotate) from
    // any intermediate /Pages nodes before flattening & reordering /Kids.
    let pages_root_id = pdf
        .catalog()
        .and_then(|catalog| catalog.get(b"Pages"))
        .and_then(Object::as_reference)
        .map_err(|e| format!("无法读取 PDF 页面树：{e}"))?;

    let mut inherited_rotates = Vec::with_capacity(expected.len());
    for &(page_id, _) in &expected {
        let rotate = materialize_inherited_page_attrs(&mut pdf, page_id, pages_root_id)?;
        inherited_rotates.push(rotate);
    }

    let removed: Vec<u32> = original
        .keys()
        .filter(|page| !selected_set.contains(page))
        .copied()
        .collect();
    if !removed.is_empty() {
        pdf.delete_pages(&removed);
    }

    // Rebuild root /Pages /Kids in the exact requested order and apply /Rotate.
    for (&(page_id, rotation), base_rotate) in expected.iter().zip(inherited_rotates) {
        let dict = pdf
            .get_object_mut(page_id)
            .and_then(Object::as_dict_mut)
            .map_err(|e| format!("无法更新 PDF 页面属性：{e}"))?;
        dict.set("Parent", Object::Reference(pages_root_id));
        if rotation != Rotation::Deg0 {
            let total = (base_rotate + i64::from(rotation.degrees())).rem_euclid(360);
            dict.set("Rotate", Object::Integer(total));
        }
    }
    {
        let root_dict = pdf
            .get_object_mut(pages_root_id)
            .and_then(Object::as_dict_mut)
            .map_err(|e| format!("无法更新 PDF 页面树：{e}"))?;
        root_dict.set(
            "Kids",
            Object::Array(
                expected
                    .iter()
                    .map(|&(id, _)| Object::Reference(id))
                    .collect(),
            ),
        );
        root_dict.set("Count", Object::Integer(expected.len() as i64));
    }
    pdf.prune_objects();

    let expected_ids: Vec<_> = expected.iter().map(|&(id, _)| id).collect();
    if !pdf.page_iter().eq(expected_ids) {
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

/// Copy any inheritable attributes defined on intermediate `/Pages` nodes down
/// to `page_id`, and return the page's effective initial `/Rotate` angle.
fn materialize_inherited_page_attrs(
    pdf: &mut lopdf::Document,
    page_id: ObjectId,
    pages_root_id: ObjectId,
) -> Result<i64, String> {
    const INHERITABLE: [&[u8]; 4] = [b"MediaBox", b"CropBox", b"Resources", b"Rotate"];
    let mut found: [Option<Object>; 4] = [None, None, None, None];
    let mut own_present = [false; 4];

    if let Ok(dict) = pdf.get_object(page_id).and_then(Object::as_dict) {
        for (slot, key) in INHERITABLE.iter().enumerate() {
            if let Ok(value) = dict.get(key) {
                own_present[slot] = true;
                found[slot] = Some(value.clone());
            }
        }
    }

    let mut cursor = pdf
        .get_object(page_id)
        .and_then(Object::as_dict)
        .ok()
        .and_then(|dict| dict.get(b"Parent").ok())
        .and_then(|obj| obj.as_reference().ok());
    let mut depth = 0usize;
    while let Some(parent_id) = cursor {
        depth += 1;
        if depth > 64 {
            break;
        }
        let Ok(dict) = pdf.get_object(parent_id).and_then(Object::as_dict) else {
            break;
        };
        for (slot, key) in INHERITABLE.iter().enumerate() {
            if found[slot].is_none() {
                if let Ok(value) = dict.get(key) {
                    found[slot] = Some(value.clone());
                }
            }
        }
        if parent_id == pages_root_id {
            break;
        }
        cursor = dict
            .get(b"Parent")
            .ok()
            .and_then(|obj| obj.as_reference().ok());
    }

    let base_rotate = found[3]
        .as_ref()
        .and_then(|obj| match obj {
            Object::Integer(v) => Some(*v),
            Object::Real(v) if v.is_finite() => Some(v.round() as i64),
            _ => None,
        })
        .unwrap_or(0);

    let dict = pdf
        .get_object_mut(page_id)
        .and_then(Object::as_dict_mut)
        .map_err(|e| format!("无法读取 PDF 页面字典：{e}"))?;
    for (slot, key) in INHERITABLE.iter().enumerate() {
        if !own_present[slot] {
            if let Some(value) = found[slot].take() {
                dict.set(*key, value);
            }
        }
    }
    Ok(base_rotate)
}

fn write_bytes_atomically(output: &Path, bytes: &[u8], prefix: &str) -> Result<(), String> {
    use std::io::Write;
    let parent = output
        .parent()
        .filter(|p| !p.as_os_str().is_empty())
        .unwrap_or(Path::new("."));
    let write_error = |e| format!("{prefix}：{e}");
    let mut temp = tempfile::NamedTempFile::new_in(parent).map_err(write_error)?;
    temp.write_all(bytes).map_err(write_error)?;
    temp.persist(output).map_err(|e| write_error(e.error))?;
    Ok(())
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct OfdExportSummary {
    pub flattened_stamps: usize,
    pub flattened_pages: Vec<u32>,
    pub unflattened_stamps: usize,
    pub unflattened_pages: Vec<u32>,
    pub removed_signatures: bool,
    pub removed_versions: bool,
    pub removed_integrity_manifest: bool,
    pub removed_extensions: bool,
    pub reference_warnings: Vec<String>,
}

impl OfdExportSummary {
    pub fn has_warning(&self) -> bool {
        self.unflattened_stamps > 0
    }

    pub fn status_note(&self) -> Option<String> {
        let mut removed = Vec::new();
        if self.removed_signatures {
            removed.push("原电子签名");
        }
        if self.removed_versions {
            removed.push("历史版本");
        }
        if self.removed_integrity_manifest {
            removed.push("完整性清单");
        }
        if self.removed_extensions {
            removed.push("扩展信息");
        }

        if self.unflattened_stamps > 0 {
            let pages = crate::pages::format_ranges(&self.unflattened_pages, "、", "–");
            return Some(format!(
                "警告：新文件第 {pages} 页有 {} 处印章未能提取，请务必检查该页或改导 PDF",
                self.unflattened_stamps
            ));
        }

        let mut parts = Vec::new();
        if self.flattened_stamps > 0 {
            let pages = crate::pages::format_ranges(&self.flattened_pages, "、", "–");
            parts.push(format!(
                "已固化第 {pages} 页共 {} 处印章外观",
                self.flattened_stamps
            ));
        }
        if !removed.is_empty() {
            parts.push(format!("已移除{}", removed.join("、")));
        }
        if parts.is_empty() {
            None
        } else {
            Some(format!("{}；请核对新文件完整性", parts.join("，")))
        }
    }
}

pub fn save_ofd(
    doc: &Document,
    source: &Path,
    output: &Path,
    pages: &[ExportPage],
) -> Result<OfdExportSummary, String> {
    check_destination(source, output)?;
    let Document::Ofd(session) = doc else {
        return Err("当前文档无法导出为 OFD".into());
    };
    let subset =
        crate::ofd_subset::extract_with_summary(session.document(), session.pages(), pages)?;
    let bytes = subset
        .document
        .to_bytes()
        .map_err(|e| format!("无法生成 OFD：{e}"))?;
    write_bytes_atomically(output, &bytes, "无法写入 OFD")?;
    Ok(OfdExportSummary {
        flattened_stamps: subset.flattened_stamps,
        flattened_pages: subset.flattened_pages,
        unflattened_stamps: subset.unflattened_stamps,
        unflattened_pages: subset.unflattened_pages,
        removed_signatures: subset.removed_signatures,
        removed_versions: subset.removed_versions,
        removed_integrity_manifest: subset.removed_integrity_manifest,
        removed_extensions: subset.removed_extensions,
        reference_warnings: subset.reference_warnings,
    })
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

    fn plain_pages(nums: &[u32]) -> Vec<ExportPage> {
        nums.iter()
            .map(|&source_page| ExportPage {
                source_page,
                rotation: Rotation::Deg0,
            })
            .collect()
    }

    #[test]
    fn page_ranges_are_sorted_deduplicated_and_checked() {
        assert_eq!(parse_pages("5，3 ～ 1、2", 5).unwrap(), [1, 2, 3, 5].into());
        for input in ["", "0", "3-6", "2-", "abc"] {
            assert!(parse_pages(input, 5).is_err(), "{input}");
        }
    }

    #[test]
    fn export_preserves_custom_order_and_rotation_for_both_source_formats() {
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

            // Reorder: page 3 (120x150) rotated 90 CW -> 150x120, followed by page 1 (80x150) unrotated.
            let pages = vec![
                ExportPage {
                    source_page: 3,
                    rotation: Rotation::Deg90,
                },
                ExportPage {
                    source_page: 1,
                    rotation: Rotation::Deg0,
                },
            ];
            save_pdf(&doc, &source, &target, &pages).unwrap();
            let output = Document::open(&target).unwrap();
            assert_eq!(output.page_count(), 2);

            let first = output.render(0, 72.0).unwrap();
            let expected_third = reference.render(2, 72.0).unwrap();
            assert_eq!(
                (first.width, first.height),
                (expected_third.height, expected_third.width),
                "{name}: page 3 rotated 90 should swap width and height"
            );

            let second = output.render(1, 72.0).unwrap();
            let expected_first = reference.render(0, 72.0).unwrap();
            assert_eq!(
                (second.width, second.height),
                (expected_first.width, expected_first.height)
            );
            assert_eq!(std::fs::read(&source).unwrap(), bytes);

            let alias = dir.path().join(format!("alias-{name}"));
            std::fs::hard_link(&source, &alias).unwrap();
            assert!(save_pdf(&doc, &source, &alias, &pages).is_err());
            assert_eq!(std::fs::read(&source).unwrap(), bytes);
        }
    }

    #[test]
    fn native_ofd_supports_reorder_and_rigid_rotation() {
        use image::ImageEncoder;
        let dir = tempfile::tempdir().unwrap();
        let source = dir.path().join("original.ofd");
        let target = dir.path().join("reordered_rotated.ofd");
        let mut original = ofdrw::OfdDocument::new();
        for (width, color) in [(80.0, [255, 0, 0]), (100.0, [0, 255, 0])] {
            let mut png = Vec::new();
            image::codecs::png::PngEncoder::new(&mut png)
                .write_image(&color, 1, 1, image::ExtendedColorType::Rgb8)
                .unwrap();
            original.add_image_page(&png, "PNG", width, 150.0).unwrap();
        }
        original.save(&source).unwrap();
        let input = Document::open(&source).unwrap();
        let selected = vec![
            ExportPage {
                source_page: 2,
                rotation: Rotation::Deg90,
            },
            ExportPage {
                source_page: 1,
                rotation: Rotation::Deg0,
            },
        ];
        save_ofd(&input, &source, &target, &selected).unwrap();
        let subset = ofdrw::OfdDocument::open(&target).unwrap();
        assert!(subset.validate_references().unwrap().is_empty());
        let out_pages = subset.pages().unwrap();
        assert_eq!(out_pages.len(), 2);
        // Page 2 (100x150) rotated 90 CW -> 150x100, placed first
        assert_eq!(out_pages[0].physical_box, Some([0.0, 0.0, 150.0, 100.0]));
        // Page 1 (80x150) unrotated, placed second
        assert_eq!(out_pages[1].physical_box, Some([0.0, 0.0, 80.0, 150.0]));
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
        let selected = plain_pages(&[2]);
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
        let subset = crate::ofd_subset::extract(&original, &pages, &plain_pages(&[2])).unwrap();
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
            &plain_pages(&[2]),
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

        let subset = crate::ofd_subset::extract(&original, &pages, &plain_pages(&[1])).unwrap();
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

    fn der_tlv(tag: u8, content: &[u8]) -> Vec<u8> {
        let mut out = vec![tag];
        if content.len() < 128 {
            out.push(content.len() as u8);
        } else {
            let bytes = content.len().to_be_bytes();
            let first = bytes.iter().position(|&b| b != 0).unwrap_or(bytes.len() - 1);
            out.push(0x80 | (bytes.len() - first) as u8);
            out.extend_from_slice(&bytes[first..]);
        }
        out.extend_from_slice(content);
        out
    }

    fn build_ses_seal_der(picture_type: &str, picture_bytes: &[u8]) -> Vec<u8> {
        let picture = der_tlv(
            0x30,
            &[
                der_tlv(0x16, picture_type.as_bytes()),
                der_tlv(0x04, picture_bytes),
                der_tlv(0x02, &[40]),
                der_tlv(0x02, &[40]),
            ]
            .concat(),
        );
        let seal_info = der_tlv(
            0x30,
            &[
                der_tlv(0x30, &[]),
                der_tlv(0x16, b"seal-test"),
                der_tlv(0x30, &[]),
                picture,
            ]
            .concat(),
        );
        // OID 1.2.156.10197.1.501 (SM3withSM2)
        let alg_oid = der_tlv(0x06, &[0x2A, 0x81, 0x1C, 0xCF, 0x55, 0x01, 0x83, 0x75]);
        der_tlv(
            0x30,
            &[
                seal_info,
                der_tlv(0x04, &[0x30, 0x00]),
                alg_oid,
                der_tlv(0x03, &[0x00, 0x01]),
            ]
            .concat(),
        )
    }

    fn attach_test_signature(
        doc: &mut ofdrw::OfdDocument,
        page_id: &str,
        boundary: [f64; 4],
        clip: Option<[f64; 4]>,
        seal_der: Vec<u8>,
        with_entries_and_tags: bool,
    ) {
        let ofd_xml = std::str::from_utf8(doc.entry("OFD.xml").unwrap().unwrap())
            .unwrap()
            .replace(
                "</ofd:DocBody>",
                "<ofd:Signatures>Doc_0/Signs/Signatures.xml</ofd:Signatures></ofd:DocBody>",
            );
        doc.set_entry("OFD.xml", ofd_xml.into_bytes()).unwrap();
        doc.set_entry(
            "Doc_0/Signs/Signatures.xml",
            br#"<?xml version="1.0" encoding="UTF-8"?><ofd:Signatures xmlns:ofd="http://www.ofdspec.org/2016"><ofd:MaxSignId>s001</ofd:MaxSignId><ofd:Signature ID="s001" Type="Seal" BaseLoc="Sign_0/Signature.xml"/></ofd:Signatures>"#
                .to_vec(),
        )
        .unwrap();
        let [bx, by, bw, bh] = boundary;
        let clip_attr = clip
            .map(|[cx, cy, cw, ch]| format!(" Clip=\"{cx} {cy} {cw} {ch}\""))
            .unwrap_or_default();
        let sig_xml = format!(
            "<?xml version=\"1.0\" encoding=\"UTF-8\"?><ofd:Signature xmlns:ofd=\"http://www.ofdspec.org/2016\"><ofd:SignedInfo><ofd:Provider ProviderName=\"test\"/><ofd:SignatureMethod>1.2.156.10197.1.501</ofd:SignatureMethod><ofd:SignatureDateTime>2026-12-07 12:00:00</ofd:SignatureDateTime><ofd:References CheckMethod=\"1.2.156.10197.1.401\"><ofd:Reference FileRef=\"/Doc_0/Document.xml\"><ofd:CheckValue>AA==</ofd:CheckValue></ofd:Reference></ofd:References><ofd:StampAnnot ID=\"st1\" PageRef=\"{page_id}\" Boundary=\"{bx} {by} {bw} {bh}\"{clip_attr}/><ofd:Seal><ofd:BaseLoc>Seal.esl</ofd:BaseLoc></ofd:Seal></ofd:SignedInfo><ofd:SignedValue>SignedValue.dat</ofd:SignedValue></ofd:Signature>"
        );
        doc.set_entry("Doc_0/Signs/Sign_0/Signature.xml", sig_xml.into_bytes())
            .unwrap();
        doc.set_entry("Doc_0/Signs/Sign_0/Seal.esl", seal_der)
            .unwrap();
        doc.set_entry("Doc_0/Signs/Sign_0/SignedValue.dat", vec![0x30, 0x00])
            .unwrap();

        if with_entries_and_tags {
            doc.set_entry(
                "OFDEntries.xml",
                br#"<?xml version="1.0" encoding="UTF-8"?><ofd:DocEntries xmlns:ofd="http://www.ofdspec.org/2016" ID="1"><ofd:SignedValue>/Doc_0/Signs/Sign_0/SignedValue.dat</ofd:SignedValue></ofd:DocEntries>"#
                    .to_vec(),
            )
            .unwrap();
            let doc_xml = std::str::from_utf8(doc.entry("Doc_0/Document.xml").unwrap().unwrap())
                .unwrap()
                .replace(
                    "</ofd:Document>",
                    "<ofd:CustomTags>Tags/CustomTags.xml</ofd:CustomTags><ofd:Extensions>Extensions.xml</ofd:Extensions></ofd:Document>",
                );
            doc.set_entry("Doc_0/Document.xml", doc_xml.into_bytes())
                .unwrap();
            doc.set_entry(
                "Doc_0/Tags/CustomTags.xml",
                br#"<?xml version="1.0" encoding="UTF-8"?><ofd:CustomTags xmlns:ofd="http://www.ofdspec.org/2016"/>"#
                    .to_vec(),
            )
            .unwrap();
            doc.set_entry(
                "Doc_0/Extensions.xml",
                br#"<?xml version="1.0" encoding="UTF-8"?><ofd:Extensions xmlns:ofd="http://www.ofdspec.org/2016"/>"#
                    .to_vec(),
            )
            .unwrap();
        }
    }

    #[test]
    fn signed_ofd_flattens_png_seal_and_supports_rotation_and_unstamped_pages() {
        use image::ImageEncoder;
        let dir = tempfile::tempdir().unwrap();
        let source = dir.path().join("signed.ofd");
        let target_stamped = dir.path().join("stamped.ofd");
        let target_rotated = dir.path().join("rotated.ofd");
        let target_unstamped = dir.path().join("unstamped.ofd");

        let mut original = ofdrw::OfdDocument::new();
        original.add_blank_page(100.0, 150.0).unwrap();
        original.add_blank_page(100.0, 150.0).unwrap();
        let page1_id = original.pages().unwrap()[0].id.clone();

        // Semi-transparent red seal PNG (8x8: 4 quadrants of 4x4 px each)
        let mut seal_png = Vec::new();
        let mut rgba = Vec::with_capacity(8 * 8 * 4);
        for y in 0..8 {
            for x in 0..8 {
                let px = match (x < 4, y < 4) {
                    (true, true) => [220, 20, 20, 255],
                    (false, true) => [220, 20, 20, 128],
                    (true, false) => [0, 0, 0, 0],
                    (false, false) => [220, 20, 20, 255],
                };
                rgba.extend_from_slice(&px);
            }
        }
        image::codecs::png::PngEncoder::new(&mut seal_png)
            .write_image(&rgba, 8, 8, image::ExtendedColorType::Rgba8)
            .unwrap();

        attach_test_signature(
            &mut original,
            &page1_id,
            [30.0, 40.0, 40.0, 40.0],
            None,
            build_ses_seal_der("PNG", &seal_png),
            true,
        );
        original.save(&source).unwrap();

        let opened = Document::open(&source).unwrap();
        let original_reopened = ofdrw::OfdDocument::open(&source).unwrap();

        // 1. Extract stamped page 1 -> seal is flattened, signatures & OFDEntries removed, pixels match!
        let summary = save_ofd(&opened, &source, &target_stamped, &plain_pages(&[1])).unwrap();
        assert_eq!(summary.flattened_stamps, 1);
        assert!(summary.removed_signatures);
        assert!(summary.removed_integrity_manifest);
        let subset = ofdrw::OfdDocument::open(&target_stamped).unwrap();
        assert!(subset.signatures().unwrap().is_empty());
        assert!(subset.entry("OFDEntries.xml").unwrap().is_none());
        assert!(subset.entry("Doc_0/Signs/Signatures.xml").unwrap().is_none());
        assert!(subset.validate_references().unwrap().is_empty());
        let actual = subset.page_rgba(0, 48.0).unwrap();
        let expected = original_reopened.page_rgba(0, 48.0).unwrap();
        assert_eq!((actual.width, actual.height), (expected.width, expected.height));
        // 校验 4 个象限中心像素（全红、半透明红、全透明白、全红）与原签章完全一致。
        let px_at = |img: &ofdrw::PageRgba, mm_x: f64, mm_y: f64| -> [u8; 4] {
            let x = ((mm_x / 100.0) * f64::from(img.width)).round() as usize;
            let y = ((mm_y / 150.0) * f64::from(img.height)).round() as usize;
            let off = (y * img.width as usize + x) * 4;
            [
                img.pixels[off],
                img.pixels[off + 1],
                img.pixels[off + 2],
                img.pixels[off + 3],
            ]
        };
        for (mx, my) in [(40.0, 50.0), (60.0, 50.0), (40.0, 70.0), (60.0, 70.0), (10.0, 10.0)] {
            let a = px_at(&actual, mx, my);
            let e = px_at(&expected, mx, my);
            for c in 0..4 {
                assert!(
                    a[c].abs_diff(e[c]) <= 2,
                    "pixel mismatch at ({mx}, {my}) mm: actual={a:?}, expected={e:?}"
                );
            }
        }
        // 透明象限 (40, 70) 应保持白底不遮挡，不透明红象限 (40, 50) 应呈红色。
        assert_eq!(px_at(&actual, 40.0, 70.0), [255, 255, 255, 255]);
        assert!(px_at(&actual, 40.0, 50.0)[0] > 200 && px_at(&actual, 40.0, 50.0)[1] < 40);

        // 2. Extract stamped page 1 rotated 90 CW -> dimensions swap and red seal stays visible.
        let rotated_summary = save_ofd(
            &opened,
            &source,
            &target_rotated,
            &[ExportPage {
                source_page: 1,
                rotation: Rotation::Deg90,
            }],
        )
        .unwrap();
        assert_eq!(rotated_summary.flattened_stamps, 1);
        let rotated_doc = ofdrw::OfdDocument::open(&target_rotated).unwrap();
        assert!(rotated_doc.validate_references().unwrap().is_empty());
        assert_eq!(
            rotated_doc.pages().unwrap()[0].physical_box,
            Some([0.0, 0.0, 150.0, 100.0])
        );
        let rotated_rgba = rotated_doc.page_rgba(0, 48.0).unwrap();
        assert!(rotated_rgba
            .pixels
            .as_chunks::<4>()
            .0
            .iter()
            .any(|px| px[0] > 200 && px[1] < 80 && px[2] < 80));

        // 3. Extract unstamped page 2 -> no stamps flattened, signature cleanly stripped.
        let unstamped_summary =
            save_ofd(&opened, &source, &target_unstamped, &plain_pages(&[2])).unwrap();
        assert_eq!(unstamped_summary.flattened_stamps, 0);
        assert!(unstamped_summary.removed_signatures);
        let unstamped_doc = ofdrw::OfdDocument::open(&target_unstamped).unwrap();
        assert!(unstamped_doc.signatures().unwrap().is_empty());
        assert!(unstamped_doc.validate_references().unwrap().is_empty());
        assert_eq!(
            unstamped_doc.page_rgba(0, 48.0).unwrap().pixels,
            original_reopened.page_rgba(1, 48.0).unwrap().pixels
        );
    }

    #[test]
    fn signed_ofd_flattens_clipped_straddling_seal_and_nested_ofd_seal() {
        use image::ImageEncoder;
        let dir = tempfile::tempdir().unwrap();

        // Case A: Clipped (骑缝章) PNG seal
        let mut clipped_doc = ofdrw::OfdDocument::new();
        clipped_doc.add_blank_page(100.0, 150.0).unwrap();
        let page_id = clipped_doc.pages().unwrap()[0].id.clone();
        // Left half red, right half blue
        let mut two_tone = Vec::new();
        let mut pixels = Vec::new();
        for _y in 0..4 {
            for x in 0..4 {
                if x < 2 {
                    pixels.extend_from_slice(&[220, 10, 10, 255]);
                } else {
                    pixels.extend_from_slice(&[10, 10, 220, 255]);
                }
            }
        }
        image::codecs::png::PngEncoder::new(&mut two_tone)
            .write_image(&pixels, 4, 4, image::ExtendedColorType::Rgba8)
            .unwrap();
        attach_test_signature(
            &mut clipped_doc,
            &page_id,
            [60.0, 50.0, 40.0, 40.0],
            Some([20.0, 0.0, 20.0, 40.0]),
            build_ses_seal_der("PNG", &two_tone),
            false,
        );
        let clipped_src = dir.path().join("clipped.ofd");
        let clipped_out = dir.path().join("clipped_out.ofd");
        clipped_doc.save(&clipped_src).unwrap();
        let summary = save_ofd(
            &Document::open(&clipped_src).unwrap(),
            &clipped_src,
            &clipped_out,
            &plain_pages(&[1]),
        )
        .unwrap();
        assert_eq!(summary.flattened_stamps, 1);
        let subset = ofdrw::OfdDocument::open(&clipped_out).unwrap();
        assert!(subset.validate_references().unwrap().is_empty());
        let rendered = subset.page_rgba(0, 48.0).unwrap();
        // Only the blue right half should be present; red left half was clipped away.
        assert!(rendered
            .pixels
            .as_chunks::<4>()
            .0
            .iter()
            .any(|px| px[2] > 200 && px[0] < 50));
        assert!(!rendered
            .pixels
            .as_chunks::<4>()
            .0
            .iter()
            .any(|px| px[0] > 200 && px[2] < 50));

        // Case B: Nested OFD vector seal
        let mut seal_ofd = ofdrw::OfdDocument::new();
        let mut red_png = Vec::new();
        image::codecs::png::PngEncoder::new(&mut red_png)
            .write_image(&[210, 20, 20, 255], 1, 1, image::ExtendedColorType::Rgba8)
            .unwrap();
        seal_ofd.add_image_page(&red_png, "PNG", 40.0, 40.0).unwrap();
        let seal_ofd_bytes = seal_ofd.to_bytes().unwrap();

        let mut nested_doc = ofdrw::OfdDocument::new();
        nested_doc.add_blank_page(100.0, 150.0).unwrap();
        let page_id = nested_doc.pages().unwrap()[0].id.clone();
        attach_test_signature(
            &mut nested_doc,
            &page_id,
            [20.0, 30.0, 40.0, 40.0],
            None,
            build_ses_seal_der("ofd", &seal_ofd_bytes),
            false,
        );
        let nested_src = dir.path().join("nested.ofd");
        let nested_out = dir.path().join("nested_out.ofd");
        nested_doc.save(&nested_src).unwrap();
        let orig_nested = ofdrw::OfdDocument::open(&nested_src).unwrap();
        let summary = save_ofd(
            &Document::open(&nested_src).unwrap(),
            &nested_src,
            &nested_out,
            &plain_pages(&[1]),
        )
        .unwrap();
        assert_eq!(summary.flattened_stamps, 1);
        let subset = ofdrw::OfdDocument::open(&nested_out).unwrap();
        assert!(subset.signatures().unwrap().is_empty());
        assert!(subset.validate_references().unwrap().is_empty());
        let actual = subset.page_rgba(0, 48.0).unwrap();
        let expected = orig_nested.page_rgba(0, 48.0).unwrap();
        assert_eq!((actual.width, actual.height), (expected.width, expected.height));
        let total_pixels = (actual.width * actual.height) as usize;
        // 仅允许 ImageObject 边界 clipPath 引起的 1px 抗锯齿差异，其余像素（含全部内部印章区）须完全一致。
        let diff_pixels = actual
            .pixels
            .as_chunks::<4>()
            .0
            .iter()
            .zip(expected.pixels.as_chunks::<4>().0.iter())
            .filter(|(a, b)| a != b)
            .count();
        assert!(
            diff_pixels * 100 < total_pixels,
            "too many differing pixels: {diff_pixels} / {total_pixels}"
        );
        // 印章中心点 (40mm, 50mm) 必须与原带章页一致呈红色。
        let cx = ((40.0 / 100.0) * f64::from(actual.width)).round() as usize;
        let cy = ((50.0 / 150.0) * f64::from(actual.height)).round() as usize;
        let off = (cy * actual.width as usize + cx) * 4;
        assert_eq!(&actual.pixels[off..off + 4], &expected.pixels[off..off + 4]);
        assert!(actual.pixels[off] > 200 && actual.pixels[off + 1] < 40);
    }

    #[test]
    fn signed_ofd_with_versions_and_unknown_extensions_and_unextractable_seal_still_exports() {
        let dir = tempfile::tempdir().unwrap();
        let source = dir.path().join("versions_and_private_seal.ofd");
        let target = dir.path().join("exported.ofd");

        let mut doc = ofdrw::OfdDocument::new();
        doc.add_blank_page(100.0, 150.0).unwrap();
        doc.add_blank_page(100.0, 150.0).unwrap();
        let page2_id = doc.pages().unwrap()[1].id.clone();

        // Attach a proprietary non-SES seal on page 2, plus Versions and vendor extensions.
        attach_test_signature(
            &mut doc,
            &page2_id,
            [20.0, 30.0, 40.0, 40.0],
            None,
            vec![0xDE, 0xAD, 0xBE, 0xEF],
            true,
        );
        let ofd_xml = std::str::from_utf8(doc.entry("OFD.xml").unwrap().unwrap())
            .unwrap()
            .replace(
                "</ofd:DocBody>",
                "<ofd:Versions><ofd:Version ID=\"v1\" Index=\"0\" Current=\"true\" BaseLoc=\"Doc_0/DocVersion.xml\"/></ofd:Versions><ofd:VendorExt>x</ofd:VendorExt></ofd:DocBody>",
            );
        doc.set_entry("OFD.xml", ofd_xml.into_bytes()).unwrap();
        let doc_xml = std::str::from_utf8(doc.entry("Doc_0/Document.xml").unwrap().unwrap())
            .unwrap()
            .replace(
                "</ofd:CommonData>",
                "<ofd:VendorCommon>y</ofd:VendorCommon></ofd:CommonData>",
            );
        doc.set_entry("Doc_0/Document.xml", doc_xml.into_bytes())
            .unwrap();
        doc.save(&source).unwrap();

        let opened = Document::open(&source).unwrap();
        let meta = opened.ofd_export_metadata().unwrap();
        assert!(meta.needs_confirmation());
        assert!(meta.has_signatures);
        assert!(meta.has_versions);
        assert!(meta.has_integrity_manifest);
        assert!(meta.has_stripped_extensions);
        assert_eq!(meta.stamped_source_pages, [2].into());

        // Export only page 2 (becomes new page 1): must succeed despite Versions, VendorExt, and private seal.
        let summary = save_ofd(&opened, &source, &target, &plain_pages(&[2])).unwrap();
        assert!(summary.removed_signatures);
        assert!(summary.removed_versions);
        assert!(summary.removed_integrity_manifest);
        assert!(summary.removed_extensions);
        assert_eq!(summary.unflattened_stamps, 1);
        assert_eq!(summary.unflattened_pages, vec![1]);
        assert!(summary.has_warning());
        assert!(summary
            .status_note()
            .unwrap()
            .contains("新文件第 1 页有 1 处印章未能提取"));

        let subset = ofdrw::OfdDocument::open(&target).unwrap();
        assert_eq!(subset.pages().unwrap().len(), 1);
        assert!(subset.signatures().unwrap().is_empty());
        assert!(subset.validate_references().unwrap().is_empty());
    }
}
