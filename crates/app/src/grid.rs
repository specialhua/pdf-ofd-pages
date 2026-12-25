use std::ops::Range;

// 单列上下各 6px，页码和操作区 30px。
const READING_ROW_EXTRA: f32 = 42.0;

/// index 是插入点之前的页数（0..=页数）。同一位置可以画在上行末尾或下行开头。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Insertion {
    pub index: usize,
    pub row: usize,
}

impl Insertion {
    /// 只有移动已有页才要扣除源页。放回原处不产生操作。
    pub fn move_destination(self, from: usize) -> Option<usize> {
        let dest = self.index - usize::from(from < self.index);
        (dest != from).then_some(dest)
    }
}

pub struct Grid {
    columns: usize,
    count: usize,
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
            count: ratios.len(),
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

    /// 在未动画的布局上命中，坐标相对滚动内容。越过中线 5px 后才切换方向。
    pub fn insertion_at(&self, x: f32, y: f32, previous: Option<Insertion>) -> Option<Insertion> {
        if self.count == 0 {
            return None;
        }
        let row = self
            .rows
            .partition_point(|&top| top <= y)
            .saturating_sub(1)
            .min(self.row_paper_heights.len() - 1);
        if y >= self.height() {
            return Some(Insertion {
                index: self.count,
                row,
            });
        }
        let start = row * self.columns;
        let (slot, delta) = if self.columns == 1 {
            let middle = self.rows[row] + 6.0 + self.row_paper_heights[row] / 2.0;
            (start, y - middle)
        } else {
            let width = self.paper_width + 8.0;
            let col = ((x / width).floor() as usize).min(self.columns - 1);
            (start + col, x - (col as f32 + 0.5) * width)
        };
        let index = match previous {
            Some(old) if delta.abs() < 5.0 && (old.index == slot || old.index == slot + 1) => {
                old.index
            }
            _ => slot + usize::from(delta >= 0.0),
        };
        Some(Insertion {
            index: index.min(self.count),
            row,
        })
    }

    /// 提示中心（内容坐标）。单列页面共享上下边界，多列只撑开鼠标所在行。
    pub fn insertion_center(&self, gap: Insertion) -> (f32, f32) {
        if self.columns == 1 {
            return ((self.paper_width + 8.0) / 2.0, self.rows[gap.index]);
        }
        let col = gap.index - gap.row * self.columns;
        (
            col as f32 * (self.paper_width + 8.0),
            self.rows[gap.row] + 4.0 + self.row_paper_heights[gap.row] / 2.0,
        )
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
    }

    #[test]
    fn shared_gap_at_row_wrap_and_partial_last_row() {
        let grid = Grid::new(3, 100.0, 400.0, &[1.0; 5]);
        let end = grid.insertion_at(320.0, 55.0, None).unwrap();
        let start = grid.insertion_at(5.0, 160.0, Some(end)).unwrap();
        assert_eq!(end, Insertion { index: 3, row: 0 });
        assert_eq!(start, Insertion { index: 3, row: 1 });
        assert_eq!(grid.insertion_center(end), (324.0, 54.0));
        assert_eq!(grid.insertion_center(start), (0.0, 192.0));
        assert_eq!(grid.insertion_at(300.0, 160.0, None).unwrap().index, 5);
        assert_eq!(grid.insertion_at(1.0, 1.0, None).unwrap().index, 0);
        assert_eq!(grid.insertion_at(1.0, 310.0, None).unwrap().index, 5);
        assert_eq!(end.move_destination(0), Some(2));
        assert_eq!(end.move_destination(4), Some(3));
        assert_eq!(end.move_destination(2), None);
        assert_eq!(end.move_destination(3), None);
    }

    #[test]
    fn vertical_insertion_ignores_x_and_resists_midpoint_jitter() {
        let grid = Grid::new(1, 800.0, 642.0, &[1.5, 0.5]);
        let above = grid.insertion_at(790.0, 300.0, None).unwrap();
        assert_eq!(above.index, 0);
        assert_eq!(grid.insertion_at(5.0, 309.0, Some(above)), Some(above));
        let below = grid.insertion_at(5.0, 315.0, Some(above)).unwrap();
        assert_eq!(below.index, 1);
        assert_eq!(grid.insertion_center(below).1, 642.0);
        assert_eq!(grid.insertion_at(5.0, 646.0, None).unwrap().index, 1);
        assert_eq!(grid.insertion_at(5.0, 1060.0, None).unwrap().index, 2);
    }
}
