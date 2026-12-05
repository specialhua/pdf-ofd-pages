//! 面向文档缩略图 L2 温缓存的极速无损 RGB8 编解码器（QOI 变体，纯 Rust 零外部依赖）。
//!
//! PDF / OFD 页面包含大面积纯白底色与单色文字区块，QOI 的游程（RLE）+ 64 槽色彩哈希表
//! 可将常见缩略图无损压缩 5x ~ 25x，且单张解码耗时在 ~1 ms 量级，几乎不影响滚动流畅度。

use slint::{Rgb8Pixel, SharedPixelBuffer};

const OP_INDEX: u8 = 0x00;
const OP_DIFF: u8 = 0x40;
const OP_LUMA: u8 = 0x80;
const OP_RUN: u8 = 0xC0;
const OP_RGB: u8 = 0xFE;
const MASK_2: u8 = 0xC0;

#[inline]
fn color_hash(r: u8, g: u8, b: u8) -> usize {
    (usize::from(r) * 3 + usize::from(g) * 5 + usize::from(b) * 7) & 63
}

pub struct CompressedRgb {
    width: u32,
    height: u32,
    data: Vec<u8>,
}

impl CompressedRgb {
    pub fn byte_len(&self) -> usize {
        self.data.len()
    }

    pub fn encode(buffer: &SharedPixelBuffer<Rgb8Pixel>) -> Self {
        let width = buffer.width();
        let height = buffer.height();
        let pixels = buffer.as_slice();
        let mut out = Vec::with_capacity((pixels.len() / 2).max(64));
        let mut index = [[0u8; 3]; 64];
        let mut prev = [0u8; 3];
        let mut run: u8 = 0;

        for (i, px) in pixels.iter().enumerate() {
            let cur = [px.r, px.g, px.b];
            if cur == prev {
                run += 1;
                if run == 62 || i + 1 == pixels.len() {
                    out.push(OP_RUN | (run - 1));
                    run = 0;
                }
                continue;
            }
            if run > 0 {
                out.push(OP_RUN | (run - 1));
                run = 0;
            }

            let h = color_hash(cur[0], cur[1], cur[2]);
            if index[h] == cur {
                out.push(OP_INDEX | (h as u8));
            } else {
                index[h] = cur;
                let dr = cur[0].wrapping_sub(prev[0]) as i8;
                let dg = cur[1].wrapping_sub(prev[1]) as i8;
                let db = cur[2].wrapping_sub(prev[2]) as i8;

                if (-2..=1).contains(&dr) && (-2..=1).contains(&dg) && (-2..=1).contains(&db) {
                    out.push(
                        OP_DIFF
                            | (((dr + 2) as u8) << 4)
                            | (((dg + 2) as u8) << 2)
                            | ((db + 2) as u8),
                    );
                } else {
                    let dr_dg = dr.wrapping_sub(dg);
                    let db_dg = db.wrapping_sub(dg);
                    if (-32..=31).contains(&dg)
                        && (-8..=7).contains(&dr_dg)
                        && (-8..=7).contains(&db_dg)
                    {
                        out.push(OP_LUMA | ((dg + 32) as u8));
                        out.push((((dr_dg + 8) as u8) << 4) | ((db_dg + 8) as u8));
                    } else {
                        out.push(OP_RGB);
                        out.push(cur[0]);
                        out.push(cur[1]);
                        out.push(cur[2]);
                    }
                }
            }
            prev = cur;
        }
        out.shrink_to_fit();
        Self {
            width,
            height,
            data: out,
        }
    }

    pub fn decode(&self) -> Option<SharedPixelBuffer<Rgb8Pixel>> {
        let total = (self.width as usize).checked_mul(self.height as usize)?;
        let mut buffer = SharedPixelBuffer::<Rgb8Pixel>::new(self.width, self.height);
        let dst = buffer.make_mut_slice();
        if total == 0 {
            return Some(buffer);
        }

        let mut index = [[0u8; 3]; 64];
        let mut prev = [0u8; 3];
        let mut pos = 0usize;
        let mut out_idx = 0usize;
        let data = &self.data;

        while out_idx < total {
            let b0 = *data.get(pos)?;
            pos += 1;
            if b0 == OP_RGB {
                let r = *data.get(pos)?;
                let g = *data.get(pos + 1)?;
                let b = *data.get(pos + 2)?;
                pos += 3;
                prev = [r, g, b];
                index[color_hash(r, g, b)] = prev;
                dst[out_idx] = Rgb8Pixel::new(r, g, b);
                out_idx += 1;
            } else {
                match b0 & MASK_2 {
                    OP_INDEX => {
                        prev = index[(b0 & 0x3F) as usize];
                        dst[out_idx] = Rgb8Pixel::new(prev[0], prev[1], prev[2]);
                        out_idx += 1;
                    }
                    OP_DIFF => {
                        let dr = ((b0 >> 4) & 0x03).wrapping_sub(2);
                        let dg = ((b0 >> 2) & 0x03).wrapping_sub(2);
                        let db = (b0 & 0x03).wrapping_sub(2);
                        prev = [
                            prev[0].wrapping_add(dr),
                            prev[1].wrapping_add(dg),
                            prev[2].wrapping_add(db),
                        ];
                        index[color_hash(prev[0], prev[1], prev[2])] = prev;
                        dst[out_idx] = Rgb8Pixel::new(prev[0], prev[1], prev[2]);
                        out_idx += 1;
                    }
                    OP_LUMA => {
                        let b1 = *data.get(pos)?;
                        pos += 1;
                        let dg = ((b0 & 0x3F) as i8).wrapping_sub(32);
                        let dr_dg = (((b1 >> 4) & 0x0F) as i8).wrapping_sub(8);
                        let db_dg = ((b1 & 0x0F) as i8).wrapping_sub(8);
                        let dr = dg.wrapping_add(dr_dg);
                        let db = dg.wrapping_add(db_dg);
                        prev = [
                            prev[0].wrapping_add(dr as u8),
                            prev[1].wrapping_add(dg as u8),
                            prev[2].wrapping_add(db as u8),
                        ];
                        index[color_hash(prev[0], prev[1], prev[2])] = prev;
                        dst[out_idx] = Rgb8Pixel::new(prev[0], prev[1], prev[2]);
                        out_idx += 1;
                    }
                    _ => {
                        // OP_RUN
                        let count = usize::from((b0 & 0x3F) + 1);
                        let end = out_idx.checked_add(count)?;
                        if end > total {
                            return None;
                        }
                        let px = Rgb8Pixel::new(prev[0], prev[1], prev[2]);
                        dst[out_idx..end].fill(px);
                        out_idx = end;
                    }
                }
            }
        }
        Some(buffer)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn lossless_roundtrip_and_high_compression_for_document_pages() {
        let mut buf = SharedPixelBuffer::<Rgb8Pixel>::new(200, 280);
        let pixels = buf.make_mut_slice();
        pixels.fill(Rgb8Pixel::new(255, 255, 255));
        // 模拟深色正文线条、浅灰表格线与红色印章
        for y in 20..260 {
            if y % 12 == 0 {
                for x in 20..180 {
                    pixels[y * 200 + x] = Rgb8Pixel::new(32, 32, 36);
                }
            }
            if y % 30 == 0 {
                for x in 10..190 {
                    pixels[y * 200 + x] = Rgb8Pixel::new(210, 210, 214);
                }
            }
        }
        for y in 180..230 {
            for x in 120..170 {
                pixels[y * 200 + x] = Rgb8Pixel::new(220, 40, 45);
            }
        }

        let compressed = CompressedRgb::encode(&buf);
        let raw_bytes = 200 * 280 * 3;
        assert!(
            compressed.byte_len() * 10 < raw_bytes,
            "expected >10x compression on document-like page, got {} vs {}",
            compressed.byte_len(),
            raw_bytes
        );

        let decoded = compressed.decode().expect("decode failed");
        assert_eq!(decoded.width(), buf.width());
        assert_eq!(decoded.height(), buf.height());
        assert_eq!(decoded.as_slice(), buf.as_slice());
    }

    #[test]
    fn lossless_roundtrip_for_gradient_and_wraparound_pixels() {
        let mut buf = SharedPixelBuffer::<Rgb8Pixel>::new(67, 53);
        for (i, px) in buf.make_mut_slice().iter_mut().enumerate() {
            *px = Rgb8Pixel::new(
                ((i * 37) & 0xFF) as u8,
                ((i * 91 + 17) & 0xFF) as u8,
                ((i * 151 + 203) & 0xFF) as u8,
            );
        }
        let compressed = CompressedRgb::encode(&buf);
        let decoded = compressed.decode().expect("decode failed");
        assert_eq!(decoded.as_slice(), buf.as_slice());
    }
}
