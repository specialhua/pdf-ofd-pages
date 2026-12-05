use std::ops::Range;

pub struct Grid {
    columns: usize,
    paper_width: f32,
    rows: Vec<f32>,
    row_paper_heights: Vec<f32>,
}

impl Grid {
    pub fn new(columns: usize, paper_width: f32, ratios: &[f32]) -> Self {
        let mut rows = vec![0.0];
        let mut row_paper_heights = Vec::new();
        for row in ratios.chunks(columns) {
            let tallest = row
                .iter()
                .map(|&ratio| Self::paper_height(paper_width, ratio))
                .fold(0.0_f32, f32::max);
            row_paper_heights.push(tallest);
            rows.push(rows.last().unwrap() + tallest + 38.0);
        }
        Self {
            columns,
            paper_width,
            rows,
            row_paper_heights,
        }
    }

    pub fn matches(&self, columns: usize, paper_width: f32) -> bool {
        self.columns == columns && self.paper_width == paper_width
    }

    pub fn visible(&self, top: f32, height: f32, count: usize) -> Range<usize> {
        if height <= 0.0 {
            return 0..0;
        }
        let first = self
            .rows
            .partition_point(|&offset| offset <= top)
            .saturating_sub(1);
        let last = self
            .rows
            .partition_point(|&offset| offset < top + height)
            .min(self.rows.len() - 1);
        (first * self.columns).min(count)..(last * self.columns).min(count)
    }

    pub fn height(&self) -> f32 {
        self.rows.last().copied().unwrap_or_default()
    }

    pub fn top(&self, index: usize) -> f32 {
        self.rows[index / self.columns]
    }

    pub fn row_paper_height(&self, index: usize) -> f32 {
        self.row_paper_heights
            .get(index / self.columns)
            .copied()
            .unwrap_or_default()
    }

    pub fn paper_height(width: f32, ratio: f32) -> f32 {
        // 极端长页留给悬浮预览完整放大，避免一张缩略图占掉过多滚动距离。
        (width * ratio.clamp(0.08, 4.0)).max(12.0)
    }

    /// 根据滚动内容坐标 `(rel_x, content_y)` 命中目标卡片槽位及是否落在右半侧。
    pub fn hit_test(
        &self,
        rel_x: f32,
        content_y: f32,
        col_width: f32,
        count: usize,
    ) -> Option<(usize, bool)> {
        if count == 0 || self.rows.len() < 2 || col_width <= 0.0 {
            return None;
        }
        let num_rows = self.rows.len() - 1;
        let row = self
            .rows
            .partition_point(|&offset| offset <= content_y.max(0.0))
            .saturating_sub(1)
            .min(num_rows - 1);
        let col_f = (rel_x / col_width).clamp(0.0, self.columns as f32 - 0.001);
        let col = (col_f.floor() as usize).min(self.columns - 1);
        let raw = row * self.columns + col;
        if raw >= count {
            Some((count - 1, true))
        } else {
            let local_x = rel_x - (col as f32) * col_width;
            Some((raw, local_x >= col_width * 0.5))
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn column_width_scales_paper_and_rows_follow_the_tallest_page() {
        let ratios = [1.4, 0.5, 1.8];
        let narrow = Grid::new(2, 100.0, &ratios);
        let wide = Grid::new(1, 200.0, &ratios);
        assert_eq!(Grid::paper_height(200.0, 1.4), 280.0);
        assert_eq!(Grid::paper_height(200.0, 0.5), 100.0);
        assert_eq!(narrow.top(2), 178.0);
        assert_eq!(narrow.row_paper_height(0), 140.0);
        assert_eq!(narrow.row_paper_height(1), 140.0);
        assert_eq!(wide.top(1), 318.0);
        assert_eq!(narrow.visible(180.0, 50.0, ratios.len()), 2..3);
        assert_eq!(narrow.hit_test(20.0, 10.0, 108.0, 3), Some((0, false)));
        assert_eq!(narrow.hit_test(90.0, 10.0, 108.0, 3), Some((0, true)));
        assert_eq!(narrow.hit_test(190.0, 200.0, 108.0, 3), Some((2, true)));
    }
}
