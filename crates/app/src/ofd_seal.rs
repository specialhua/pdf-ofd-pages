//! 提取并扁平化 OFD 电子签章（SES v1–v5）的视觉印模，供原生 OFD 子集导出固化使用。

use image::ImageEncoder;
use ofdrw::{OfdDocument, SignatureInfo, SignatureStampInfo};
use std::collections::BTreeMap;

/// 解析后的静态印章图像数据（仅保留 PNG / JPG 两种通用 OFD 图像格式）。
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SealImage {
    pub format: &'static str,
    pub extension: &'static str,
    pub bytes: Vec<u8>,
}

/// 需要写入某一页前景层的已解析印章图元。
#[derive(Clone, Debug)]
pub struct ResolvedStamp {
    pub image: SealImage,
    /// 页面坐标系下的对象包围盒 `[x, y, width, height]`（单位 mm）。
    pub boundary: [f64; 4],
    /// 非 PNG 图像无法直接像素裁剪时，退回使用 OFD 原生对象裁剪矩形 `[x, y, w, h]`（相对 `boundary`）。
    pub clip_local: Option<[f64; 4]>,
}

/// 单个签章外观的解析结果。
#[derive(Clone, Debug)]
pub enum StampResolution {
    /// 成功提取并准备好写入前景层的静态印章图元。
    Flattened(ResolvedStamp),
    /// 无视觉印章（例如无有效包围盒、裁剪为空，或纯数字签名）。
    NoVisual,
    /// 检测到签章位置但无法提取印章图像，跳过固化并记录原因提醒用户核对。
    Unextractable(String),
}

/// 缓存按源页提取的 SVG 印章外观，避免同一页多个签章重复调用 `page_svg`。
#[derive(Default)]
pub struct SealExtractor {
    svg_stamps_by_page: BTreeMap<usize, Vec<(String, SealImage)>>,
}

impl SealExtractor {
    /// 提取单个签章外观对应的静态图像；无法提取时返回 `Unextractable` 而不阻断导出。
    pub fn resolve_stamp(
        &mut self,
        source: &OfdDocument,
        source_page_index: usize,
        signature: &SignatureInfo,
        stamp: &SignatureStampInfo,
    ) -> StampResolution {
        let Some([bx, by, bw, bh]) = stamp.boundary else {
            return StampResolution::NoVisual;
        };
        if ![bx, by, bw, bh].iter().all(|v| v.is_finite()) || bw <= 0.0 || bh <= 0.0 {
            return StampResolution::NoVisual;
        }

        let base_image =
            match self.extract_base_image(source, source_page_index, signature, stamp) {
                Ok(Some(image)) => image,
                Ok(None) => return StampResolution::NoVisual,
                Err(reason) => return StampResolution::Unextractable(reason),
            };

        if let Some([cx, cy, cw, ch]) = stamp.clip {
            if ![cx, cy, cw, ch].iter().all(|v| v.is_finite()) || cw <= 0.0 || ch <= 0.0 {
                return StampResolution::NoVisual;
            }
            let x0 = cx.max(0.0);
            let y0 = cy.max(0.0);
            let x1 = (cx + cw).min(bw);
            let y1 = (cy + ch).min(bh);
            if x1 <= x0 || y1 <= y0 {
                return StampResolution::NoVisual;
            }
            if base_image.format == "PNG" {
                if let Some((cropped, cropped_boundary)) =
                    crop_png_for_clip(&base_image.bytes, [bx, by, bw, bh], [x0, y0, x1, y1])
                {
                    return StampResolution::Flattened(ResolvedStamp {
                        image: SealImage {
                            format: "PNG",
                            extension: "png",
                            bytes: cropped,
                        },
                        boundary: cropped_boundary,
                        clip_local: None,
                    });
                }
            }
            return StampResolution::Flattened(ResolvedStamp {
                image: base_image,
                boundary: [bx, by, bw, bh],
                clip_local: Some([x0, y0, x1 - x0, y1 - y0]),
            });
        }

        StampResolution::Flattened(ResolvedStamp {
            image: base_image,
            boundary: [bx, by, bw, bh],
            clip_local: None,
        })
    }

    fn extract_base_image(
        &mut self,
        source: &OfdDocument,
        source_page_index: usize,
        signature: &SignatureInfo,
        stamp: &SignatureStampInfo,
    ) -> Result<Option<SealImage>, String> {
        // 1. 优先直接从独立 Seal.esl 或 SignedValue.dat（SES v1–v5）解析原始印章图元。
        let der_picture = extract_seal_picture_from_signature(source, signature);
        if let Some((pic_type, pic_bytes)) = der_picture {
            if let Some((format, extension)) = sniff_direct_image_format(pic_bytes) {
                return Ok(Some(SealImage {
                    format,
                    extension,
                    bytes: pic_bytes.to_vec(),
                }));
            }
            // 嵌套 OFD 印章、SVG 印章或 BMP/GIF/TIFF/JB2/JP2 印章优先复用 ofdrw 透明渲染结果。
            if let Some(svg_image) =
                self.stamp_image_from_page_svg(source, source_page_index, &stamp.id)
            {
                return Ok(Some(svg_image));
            }
            // 兼容 SES v1 等 ofdrw 未直接渲染的嵌套 OFD 印章：自行渲染并将白底转为透明。
            if pic_type.eq_ignore_ascii_case("ofd") || pic_bytes.starts_with(b"PK") {
                if let Some(png) = render_nested_ofd_seal_png(pic_bytes) {
                    return Ok(Some(SealImage {
                        format: "PNG",
                        extension: "png",
                        bytes: png,
                    }));
                }
            }
            return Err(format!(
                "无法转换电子印章图像格式（{pic_type}），请导出为 PDF"
            ));
        }

        // 2. DER 未命中时再兜底查一次 page_svg（兼容非常规包装的签章）。
        if let Some(svg_image) =
            self.stamp_image_from_page_svg(source, source_page_index, &stamp.id)
        {
            return Ok(Some(svg_image));
        }

        // 3. 无独立印章文件且显式声明为纯数字签名（Type="Sign"）时，无视觉印章可固化。
        if signature.seal_path.is_none() && signature.signature_type.as_deref() == Some("Sign") {
            return Ok(None);
        }

        Err("无法提取电子印章外观，请导出为 PDF".into())
    }

    fn stamp_image_from_page_svg(
        &mut self,
        source: &OfdDocument,
        source_page_index: usize,
        stamp_id: &str,
    ) -> Option<SealImage> {
        let stamps = self
            .svg_stamps_by_page
            .entry(source_page_index)
            .or_insert_with(|| {
                source
                    .page_svg(source_page_index)
                    .ok()
                    .map(|svg| parse_svg_stamp_images(&svg))
                    .unwrap_or_default()
            });
        stamps
            .iter()
            .find(|(id, _)| id == stamp_id)
            .map(|(_, image)| image.clone())
    }
}

fn sniff_direct_image_format(bytes: &[u8]) -> Option<(&'static str, &'static str)> {
    if bytes.starts_with(&[0x89, b'P', b'N', b'G', 0x0D, 0x0A, 0x1A, 0x0A]) {
        Some(("PNG", "png"))
    } else if bytes.starts_with(&[0xFF, 0xD8, 0xFF]) {
        Some(("JPG", "jpg"))
    } else {
        None
    }
}

fn extract_seal_picture_from_signature<'a>(
    source: &'a OfdDocument,
    signature: &SignatureInfo,
) -> Option<(&'a str, &'a [u8])> {
    if let Some(path) = signature.seal_path.as_deref() {
        if let Ok(Some(bytes)) = source.entry(path) {
            if let Some(pic) = extract_picture_from_ses_seal(bytes) {
                return Some(pic);
            }
        }
    }
    if let Ok(Some(bytes)) = source.entry(&signature.signed_value_path) {
        if let Some(pic) = extract_picture_from_ses_signed_value(bytes) {
            return Some(pic);
        }
        if let Some(pic) = extract_picture_from_ses_seal(bytes) {
            return Some(pic);
        }
        if let Some(pic) = extract_picture_from_cms_signed_data(bytes) {
            return Some(pic);
        }
    }
    None
}

/// 兼容外层采用 CMS/PKCS#7 `ContentInfo { SignedData { encapContentInfo } }` 包装的签章数据。
pub fn extract_picture_from_cms_signed_data(der: &[u8]) -> Option<(&str, &[u8])> {
    let content_info = der_sequence_items(der)?;
    let (oid_tag, _) = *content_info.first()?;
    let (ctx_tag, ctx_val) = *content_info.get(1)?;
    if oid_tag != 0x06 || ctx_tag != 0xA0 {
        return None;
    }
    let signed_data = der_sequence_items(ctx_val)?;
    let (encap_tag, encap_val) = *signed_data.get(2)?;
    if encap_tag != 0x30 {
        return None;
    }
    let encap_items = der_items(encap_val)?;
    let (_, econtent_ctx) = encap_items.into_iter().find(|&(tag, _)| tag == 0xA0)?;
    let (oct_tag, inner, rest) = read_der_tlv(econtent_ctx)?;
    if oct_tag != 0x04 || !rest.is_empty() {
        return None;
    }
    extract_picture_from_ses_signed_value(inner).or_else(|| extract_picture_from_ses_seal(inner))
}

/// 从 `SES_Signature`（GM/T 0031-2014 v1/v2/v3 及 GB/T 38540-2020 v4/v5）提取印章图片。
pub fn extract_picture_from_ses_signed_value(der: &[u8]) -> Option<(&str, &[u8])> {
    let top = der_sequence_items(der)?;
    let (to_sign_tag, to_sign_val) = *top.first()?;
    if to_sign_tag != 0x30 {
        return None;
    }
    let to_sign_items = der_items(to_sign_val)?;
    // TBS_Sign ::= SEQUENCE { version INTEGER, eseal SESeal, ... }
    let (eseal_tag, eseal_val) = *to_sign_items.get(1)?;
    if eseal_tag != 0x30 {
        return None;
    }
    extract_picture_from_ses_seal_body(eseal_val)
}

/// 从 `SESeal`（GM/T 0031-2014 及 GB/T 38540-2020）提取印章图片。
pub fn extract_picture_from_ses_seal(der: &[u8]) -> Option<(&str, &[u8])> {
    let (tag, body, rest) = read_der_tlv(der)?;
    if !rest.is_empty() {
        return None;
    }
    if tag == 0x04 {
        return extract_picture_from_ses_seal(body);
    }
    if tag != 0x30 {
        return None;
    }
    extract_picture_from_ses_seal_body(body)
}

fn extract_picture_from_ses_seal_body(body: &[u8]) -> Option<(&str, &[u8])> {
    let seal_items = der_items(body)?;
    // SESeal ::= SEQUENCE { esealInfo SES_SealInfo, ... }
    let (info_tag, info_val) = *seal_items.first()?;
    if info_tag != 0x30 {
        return None;
    }
    let info_items = der_items(info_val)?;
    // SES_SealInfo ::= SEQUENCE { header, esID, property, picture, extDatas OPTIONAL }
    let (pic_tag, pic_val) = *info_items.get(3)?;
    if pic_tag != 0x30 {
        return None;
    }
    let pic_items = der_items(pic_val)?;
    // SES_ESPictrueInfo ::= SEQUENCE { type IA5String, data OCTET STRING, width INTEGER, height INTEGER }
    let (type_tag, type_val) = *pic_items.first()?;
    let (data_tag, data_val) = *pic_items.get(1)?;
    if !matches!(type_tag, 0x16 | 0x0C | 0x13) || data_tag != 0x04 || data_val.is_empty() {
        return None;
    }
    let pic_type = std::str::from_utf8(type_val).ok()?.trim();
    Some((pic_type, data_val))
}

fn der_sequence_items(der: &[u8]) -> Option<Vec<(u8, &[u8])>> {
    let (tag, body, rest) = read_der_tlv(der)?;
    if tag != 0x30 || !rest.is_empty() {
        return None;
    }
    der_items(body)
}

fn der_items(mut input: &[u8]) -> Option<Vec<(u8, &[u8])>> {
    let mut items = Vec::new();
    while !input.is_empty() {
        let (tag, value, rest) = read_der_tlv(input)?;
        items.push((tag, value));
        input = rest;
    }
    Some(items)
}

fn read_der_tlv(input: &[u8]) -> Option<(u8, &[u8], &[u8])> {
    let &tag = input.first()?;
    let &len_byte = input.get(1)?;
    let (length, header_len) = if len_byte & 0x80 == 0 {
        (len_byte as usize, 2usize)
    } else {
        let count = (len_byte & 0x7F) as usize;
        if count == 0 || count > 4 {
            return None;
        }
        let len_bytes = input.get(2..2 + count)?;
        let mut length = 0usize;
        for &b in len_bytes {
            length = (length << 8) | b as usize;
        }
        (length, 2 + count)
    };
    let end = header_len.checked_add(length)?;
    let value = input.get(header_len..end)?;
    let rest = input.get(end..)?;
    Some((tag, value, rest))
}

fn parse_svg_stamp_images(svg: &str) -> Vec<(String, SealImage)> {
    let Ok(doc) = roxmltree::Document::parse(svg) else {
        return Vec::new();
    };
    let mut out = Vec::new();
    for node in doc.descendants().filter(|n| n.is_element()) {
        if node.tag_name().name() != "image" {
            continue;
        }
        let Some(stamp_id) = node.attribute("data-ofd-stamp") else {
            continue;
        };
        let Some(href) = node.attribute("href") else {
            continue;
        };
        if let Some(image) = decode_data_uri_image(href) {
            out.push((stamp_id.to_owned(), image));
        }
    }
    out
}

fn decode_data_uri_image(href: &str) -> Option<SealImage> {
    let rest = href.strip_prefix("data:")?;
    let (meta, payload) = rest.split_once(',')?;
    if !meta.ends_with(";base64") {
        return None;
    }
    let mime = meta.strip_suffix(";base64")?;
    let bytes = decode_base64(payload)?;
    let (format, extension) = match mime {
        "image/png" => ("PNG", "png"),
        "image/jpeg" | "image/jpg" => ("JPG", "jpg"),
        _ => sniff_direct_image_format(&bytes)?,
    };
    Some(SealImage {
        format,
        extension,
        bytes,
    })
}

fn decode_base64(input: &str) -> Option<Vec<u8>> {
    let mut out = Vec::with_capacity(input.len() * 3 / 4);
    let mut buf = [0u8; 4];
    let mut count = 0usize;
    let mut padding = 0usize;
    for b in input.bytes() {
        if b.is_ascii_whitespace() {
            continue;
        }
        if b == b'=' {
            padding += 1;
            buf[count] = 0;
            count += 1;
        } else {
            if padding > 0 {
                return None;
            }
            let val = match b {
                b'A'..=b'Z' => b - b'A',
                b'a'..=b'z' => b - b'a' + 26,
                b'0'..=b'9' => b - b'0' + 52,
                b'+' => 62,
                b'/' => 63,
                _ => return None,
            };
            buf[count] = val;
            count += 1;
        }
        if count == 4 {
            out.push((buf[0] << 2) | (buf[1] >> 4));
            if padding < 2 {
                out.push((buf[1] << 4) | (buf[2] >> 2));
            }
            if padding == 0 {
                out.push((buf[2] << 6) | buf[3]);
            }
            count = 0;
            padding = 0;
        }
    }
    if count != 0 {
        return None;
    }
    Some(out)
}

/// 兜底渲染嵌套 OFD 印章：将白底像素反合成出透明通道，避免遮挡正文文字。
fn render_nested_ofd_seal_png(ofd_bytes: &[u8]) -> Option<Vec<u8>> {
    let seal_doc = OfdDocument::from_bytes(ofd_bytes).ok()?;
    let mut page = seal_doc.page_rgba(0, 144.0).ok()?;
    for px in page.pixels.as_chunks_mut::<4>().0 {
        let min_ch = px[0].min(px[1]).min(px[2]);
        let alpha = 255u8.saturating_sub(min_ch);
        if alpha == 0 {
            px[0] = 0;
            px[1] = 0;
            px[2] = 0;
            px[3] = 0;
        } else if alpha < 255 {
            let a = u16::from(alpha);
            let unmatte = |c: u8| -> u8 {
                let bg = 255u16 - a;
                let fg = u16::from(c).saturating_sub(bg);
                ((fg * 255 + a / 2) / a).min(255) as u8
            };
            px[0] = unmatte(px[0]);
            px[1] = unmatte(px[1]);
            px[2] = unmatte(px[2]);
            px[3] = alpha;
        }
    }
    let mut png = Vec::new();
    image::codecs::png::PngEncoder::new(&mut png)
        .write_image(
            &page.pixels,
            page.width,
            page.height,
            image::ExtendedColorType::Rgba8,
        )
        .ok()?;
    Some(png)
}

/// 按相对印章包围盒的交集裁剪区 `[x0, y0, x1, y1]`（mm）裁剪 PNG，并计算精确落位包围盒。
fn crop_png_for_clip(
    png_bytes: &[u8],
    boundary: [f64; 4],
    local_rect: [f64; 4],
) -> Option<(Vec<u8>, [f64; 4])> {
    let img = image::load_from_memory_with_format(png_bytes, image::ImageFormat::Png)
        .ok()?
        .to_rgba8();
    let (w, h) = img.dimensions();
    if w == 0 || h == 0 {
        return None;
    }
    let [bx, by, bw, bh] = boundary;
    let [x0, y0, x1, y1] = local_rect;
    let px0 = ((x0 / bw) * f64::from(w)).floor().clamp(0.0, f64::from(w)) as u32;
    let py0 = ((y0 / bh) * f64::from(h)).floor().clamp(0.0, f64::from(h)) as u32;
    let px1 = ((x1 / bw) * f64::from(w)).ceil().clamp(0.0, f64::from(w)) as u32;
    let py1 = ((y1 / bh) * f64::from(h)).ceil().clamp(0.0, f64::from(h)) as u32;
    if px1 <= px0 || py1 <= py0 {
        return None;
    }
    let cropped = image::imageops::crop_imm(&img, px0, py0, px1 - px0, py1 - py0).to_image();
    let mut out = Vec::new();
    image::codecs::png::PngEncoder::new(&mut out)
        .write_image(
            cropped.as_raw(),
            cropped.width(),
            cropped.height(),
            image::ExtendedColorType::Rgba8,
        )
        .ok()?;
    let out_boundary = [
        bx + (f64::from(px0) / f64::from(w)) * bw,
        by + (f64::from(py0) / f64::from(h)) * bh,
        (f64::from(px1 - px0) / f64::from(w)) * bw,
        (f64::from(py1 - py0) / f64::from(h)) * bh,
    ];
    Some((out, out_boundary))
}

#[cfg(test)]
mod tests {
    use super::*;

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

    #[test]
    fn parses_ses_v1_signed_value_with_bitstring_time_info() {
        let sample_png = [0x89, b'P', b'N', b'G', 0x0D, 0x0A, 0x1A, 0x0A, 1, 2, 3];
        let picture = der_tlv(
            0x30,
            &[
                der_tlv(0x16, b"PNG"),
                der_tlv(0x04, &sample_png),
                der_tlv(0x02, &[42]),
                der_tlv(0x02, &[42]),
            ]
            .concat(),
        );
        let seal_info = der_tlv(
            0x30,
            &[
                der_tlv(0x30, &[]),
                der_tlv(0x16, b"seal-1"),
                der_tlv(0x30, &[]),
                picture,
            ]
            .concat(),
        );
        let eseal = der_tlv(0x30, &[seal_info, der_tlv(0x30, &[])].concat());
        // SES v1 TBS_Sign uses BIT STRING (0x03) for timeInfo instead of GeneralizedTime.
        let tbs = der_tlv(
            0x30,
            &[
                der_tlv(0x02, &[1]),
                eseal.clone(),
                der_tlv(0x03, &[0, 0x11, 0x22]),
                der_tlv(0x03, &[0, 0xAA]),
                der_tlv(0x16, b"Doc_0/Document.xml"),
            ]
            .concat(),
        );
        let signed_value = der_tlv(0x30, &[tbs, der_tlv(0x03, &[0, 0xBB])].concat());

        assert_eq!(
            extract_picture_from_ses_seal(&eseal),
            Some(("PNG", sample_png.as_slice()))
        );
        assert_eq!(
            extract_picture_from_ses_signed_value(&signed_value),
            Some(("PNG", sample_png.as_slice()))
        );

        // Also verify CMS/PKCS#7 ContentInfo -> SignedData wrapping.
        let encap = der_tlv(
            0x30,
            &[
                der_tlv(0x06, &[0x2A, 0x86, 0x48, 0x86, 0xF7, 0x0D, 0x01, 0x07, 0x01]),
                der_tlv(0xA0, &der_tlv(0x04, &signed_value)),
            ]
            .concat(),
        );
        let signed_data = der_tlv(
            0x30,
            &[der_tlv(0x02, &[1]), der_tlv(0x31, &[]), encap].concat(),
        );
        let cms = der_tlv(
            0x30,
            &[
                der_tlv(0x06, &[0x2A, 0x86, 0x48, 0x86, 0xF7, 0x0D, 0x01, 0x07, 0x02]),
                der_tlv(0xA0, &signed_data),
            ]
            .concat(),
        );
        assert_eq!(
            extract_picture_from_cms_signed_data(&cms),
            Some(("PNG", sample_png.as_slice()))
        );
    }

    #[test]
    fn decodes_base64_and_crops_png_clip_accurately() {
        assert_eq!(decode_base64("SGVsbG8=").as_deref(), Some(b"Hello".as_slice()));
        assert_eq!(decode_base64("YWJj").as_deref(), Some(b"abc".as_slice()));

        // 4x2 RGBA image: left half red, right half green.
        let mut pixels = Vec::new();
        for _y in 0..2 {
            for x in 0..4 {
                if x < 2 {
                    pixels.extend_from_slice(&[255, 0, 0, 255]);
                } else {
                    pixels.extend_from_slice(&[0, 255, 0, 255]);
                }
            }
        }
        let mut png = Vec::new();
        image::codecs::png::PngEncoder::new(&mut png)
            .write_image(&pixels, 4, 2, image::ExtendedColorType::Rgba8)
            .unwrap();

        let (cropped, bounds) =
            crop_png_for_clip(&png, [10.0, 20.0, 40.0, 20.0], [20.0, 0.0, 40.0, 20.0]).unwrap();
        assert_eq!(bounds, [30.0, 20.0, 20.0, 20.0]);
        let decoded = image::load_from_memory_with_format(&cropped, image::ImageFormat::Png)
            .unwrap()
            .to_rgba8();
        assert_eq!(decoded.dimensions(), (2, 2));
        assert_eq!(decoded.get_pixel(0, 0).0, [0, 255, 0, 255]);
    }
}
