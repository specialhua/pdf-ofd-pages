use std::ops::Range;

// 单列上下各 6px，页码和操作区 30px。
const READING_ROW_EXTRA: f32 = 42.0;

pub struct Grid {
    columns: usize,
    paper_width: f32,
    view_height: f32,
    rows: Vec<f32>,
    row_paper_heights: Vec<f32>,
}

impl Grid {
    pub fn new(columns: usize, paper_width: f32, view_height: f32, ratios: &[f32]) -> Self {
        let mut rows = vec![0.0];
        let mut row_paper_heights = Vec::new();
        let extra = if columns == 1 {
            READING_ROW_EXTRA
        } else {
            38.0
        };
        for row in ratios.chunks(columns) {
            let tallest = row
                .iter()
                .map(|&ratio| Self::fit(columns, paper_width, view_height, ratio).1)
                .fold(0.0_f32, f32::max);
            row_paper_heights.push(tallest);
            rows.push(rows.last().unwrap() + tallest + extra);
        }
        Self {
            columns,
            paper_width,
            view_height,
            rows,
            row_paper_heights,
        }
    }

    pub fn matches(&self, columns: usize, paper_width: f32, view_height: f32) -> bool {
        self.columns == columns
            && self.paper_width == paper_width
            && (columns != 1 || self.view_height == view_height)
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

    pub fn paper_size(&self, ratio: f32) -> (f32, f32) {
        Self::fit(self.columns, self.paper_width, self.view_height, ratio)
    }

    fn fit(columns: usize, width: f32, view_height: f32, ratio: f32) -> (f32, f32) {
        if columns == 1 && ratio.is_finite() && ratio > 0.0 {
            // 横页受宽度限制，长页保留原比例。
            let height = (view_height - READING_ROW_EXTRA)
                .max(1.0)
                .min(width * ratio);
            return (height / ratio, height);
        }
        // 极端长页留给悬浮预览完整放大，避免一张缩略图占掉过多滚动距离。
        (width, (width * ratio.clamp(0.08, 4.0)).max(12.0))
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
    fn reading_layout_fits_mixed_pages_and_tracks_height_changes() {
        let grid = Grid::new(1, 800.0, 642.0, &[1.5, 0.5, 10.0]);
        assert_eq!(grid.paper_size(1.5), (400.0, 600.0));
        assert_eq!(grid.paper_size(0.5), (800.0, 400.0));
        assert_eq!(grid.paper_size(10.0), (60.0, 600.0));
        assert_eq!(grid.top(2), 1084.0);
        assert_eq!(grid.visible(0.0, 642.0, 3), 0..1);
        assert_eq!(grid.visible(642.0, 642.0, 3), 1..3);
        assert!(!grid.matches(1, 800.0, 742.0));
    }

    #[test]
    fn column_width_scales_paper_and_rows_follow_the_tallest_page() {
        let ratios = [1.4, 0.5, 1.8];
        let narrow = Grid::new(2, 100.0, 200.0, &ratios);
        let wide = Grid::new(1, 200.0, 322.0, &ratios);
        assert_eq!(wide.paper_size(1.4), (200.0, 280.0));
        assert_eq!(wide.paper_size(0.5), (200.0, 100.0));
        assert_eq!(narrow.top(2), 178.0);
        assert_eq!(narrow.row_paper_height(0), 140.0);
        assert_eq!(narrow.row_paper_height(1), 140.0);
        assert_eq!(wide.top(1), 322.0);
        assert_eq!(narrow.visible(180.0, 50.0, ratios.len()), 2..3);
        assert_eq!(narrow.hit_test(20.0, 10.0, 108.0, 3), Some((0, false)));
        assert_eq!(narrow.hit_test(90.0, 10.0, 108.0, 3), Some((0, true)));
        assert_eq!(narrow.hit_test(190.0, 200.0, 108.0, 3), Some((2, true)));
    }
}
