use crate::extract;

const MAX_HISTORY: usize = 64;

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub enum Rotation {
    #[default]
    Deg0,
    Deg90,
    Deg180,
    Deg270,
}

impl Rotation {
    pub fn cw(self) -> Self {
        match self {
            Self::Deg0 => Self::Deg90,
            Self::Deg90 => Self::Deg180,
            Self::Deg180 => Self::Deg270,
            Self::Deg270 => Self::Deg0,
        }
    }

    pub fn ccw(self) -> Self {
        match self {
            Self::Deg0 => Self::Deg270,
            Self::Deg90 => Self::Deg0,
            Self::Deg180 => Self::Deg90,
            Self::Deg270 => Self::Deg180,
        }
    }

    pub fn degrees(self) -> i32 {
        match self {
            Self::Deg0 => 0,
            Self::Deg90 => 90,
            Self::Deg180 => 180,
            Self::Deg270 => 270,
        }
    }

    pub fn swaps_axes(self) -> bool {
        matches!(self, Self::Deg90 | Self::Deg270)
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Page {
    pub source_index: usize,
    pub selected: bool,
    pub rotation: Rotation,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ExportPage {
    pub source_page: u32,
    pub rotation: Rotation,
}

#[derive(Default)]
pub struct PageList {
    pub entries: Vec<Page>,
    source_count: usize,
    undo_stack: Vec<Vec<Page>>,
    redo_stack: Vec<Vec<Page>>,
    last_clicked: Option<usize>,
    exported_snapshot: Option<Vec<ExportPage>>,
}

impl PageList {
    pub fn new(count: usize) -> Self {
        Self {
            entries: Self::initial_entries(count),
            source_count: count,
            undo_stack: Vec::new(),
            redo_stack: Vec::new(),
            last_clicked: None,
            exported_snapshot: None,
        }
    }

    fn initial_entries(count: usize) -> Vec<Page> {
        (0..count)
            .map(|source_index| Page {
                source_index,
                selected: false,
                rotation: Rotation::Deg0,
            })
            .collect()
    }

    fn push_undo(&mut self) {
        if self.undo_stack.len() >= MAX_HISTORY {
            self.undo_stack.remove(0);
        }
        self.undo_stack.push(self.entries.clone());
        self.redo_stack.clear();
    }

    pub fn can_undo(&self) -> bool {
        !self.undo_stack.is_empty()
    }

    pub fn can_redo(&self) -> bool {
        !self.redo_stack.is_empty()
    }

    pub fn is_modified(&self) -> bool {
        self.entries.len() != self.source_count
            || self
                .entries
                .iter()
                .enumerate()
                .any(|(slot, page)| page.source_index != slot || page.rotation != Rotation::Deg0)
    }

    pub fn all_export_pages(&self) -> Vec<ExportPage> {
        self.entries
            .iter()
            .map(|page| ExportPage {
                source_page: (page.source_index + 1) as u32,
                rotation: page.rotation,
            })
            .collect()
    }

    /// 仅当本次导出的页序与旋转完全覆盖当前全部页面时，记录为已导出快照。
    pub fn mark_exported(&mut self, exported: &[ExportPage]) -> bool {
        if self.all_export_pages() == exported {
            self.exported_snapshot = Some(exported.to_vec());
            true
        } else {
            false
        }
    }

    pub fn has_unsaved_edits(&self) -> bool {
        if !self.is_modified() {
            return false;
        }
        self.exported_snapshot
            .as_deref()
            .is_none_or(|snapshot| snapshot != self.all_export_pages())
    }

    pub fn selected_count(&self) -> usize {
        self.entries.iter().filter(|page| page.selected).count()
    }

    pub fn toggle_at(&mut self, slot: usize, shift: bool) {
        if slot >= self.entries.len() {
            return;
        }
        if shift {
            if let Some(anchor) = self.last_clicked.filter(|&a| a < self.entries.len()) {
                let target = if anchor == slot {
                    !self.entries[slot].selected
                } else {
                    self.entries[anchor].selected
                };
                let (start, end) = if anchor <= slot {
                    (anchor, slot)
                } else {
                    (slot, anchor)
                };
                for page in &mut self.entries[start..=end] {
                    page.selected = target;
                }
                self.last_clicked = Some(slot);
                return;
            }
        }
        self.entries[slot].selected = !self.entries[slot].selected;
        self.last_clicked = Some(slot);
    }

    /// 批量改选会进入撤销历史，避免误点「清空」「反选」丢掉长文档里辛苦勾好的选择；
    /// 单页勾选不入栈，免得几十次点击挤占撤销历史。
    pub fn select_all(&mut self, selected: bool) -> bool {
        let changed = self.entries.iter().any(|page| page.selected != selected);
        if changed {
            self.push_undo();
            for page in &mut self.entries {
                page.selected = selected;
            }
        }
        if !selected {
            self.last_clicked = None;
        }
        changed
    }

    pub fn invert_selection(&mut self) -> bool {
        if self.entries.is_empty() {
            return false;
        }
        self.push_undo();
        for page in &mut self.entries {
            page.selected = !page.selected;
        }
        true
    }

    pub fn add_range(&mut self, text: &str) -> Result<usize, String> {
        let numbers = extract::parse_pages(text, self.entries.len())?;
        if numbers
            .iter()
            .any(|&number| !self.entries[number as usize - 1].selected)
        {
            self.push_undo();
        }
        let mut added = 0;
        for number in numbers {
            let page = &mut self.entries[number as usize - 1];
            if !page.selected {
                page.selected = true;
                added += 1;
            }
        }
        Ok(added)
    }

    pub fn rotate_at(&mut self, slot: usize, clockwise: bool) -> bool {
        if slot >= self.entries.len() {
            return false;
        }
        self.push_undo();
        let page = &mut self.entries[slot];
        page.rotation = if clockwise {
            page.rotation.cw()
        } else {
            page.rotation.ccw()
        };
        true
    }

    pub fn rotate_selected(&mut self, clockwise: bool) -> usize {
        let count = self.selected_count();
        if count == 0 {
            return 0;
        }
        self.push_undo();
        for page in &mut self.entries {
            if page.selected {
                page.rotation = if clockwise {
                    page.rotation.cw()
                } else {
                    page.rotation.ccw()
                };
            }
        }
        count
    }

    pub fn move_page(&mut self, from: usize, to: usize) -> bool {
        if from >= self.entries.len() || to >= self.entries.len() || from == to {
            return false;
        }
        self.push_undo();
        let page = self.entries.remove(from);
        self.entries.insert(to, page);
        self.last_clicked = Some(to);
        true
    }

    pub fn remove_at(&mut self, slot: usize) -> bool {
        if slot >= self.entries.len() {
            return false;
        }
        self.push_undo();
        self.entries.remove(slot);
        self.last_clicked = None;
        true
    }

    pub fn remove_selected(&mut self) -> usize {
        let count = self.selected_count();
        if count == 0 {
            return 0;
        }
        self.push_undo();
        self.entries.retain(|page| !page.selected);
        self.last_clicked = None;
        count
    }

    pub fn reset(&mut self) -> bool {
        if !self.is_modified() {
            return false;
        }
        self.push_undo();
        self.entries = Self::initial_entries(self.source_count);
        self.last_clicked = None;
        true
    }

    pub fn undo(&mut self) -> bool {
        let Some(previous) = self.undo_stack.pop() else {
            return false;
        };
        self.redo_stack
            .push(std::mem::replace(&mut self.entries, previous));
        self.last_clicked = None;
        true
    }

    pub fn redo(&mut self) -> bool {
        let Some(next) = self.redo_stack.pop() else {
            return false;
        };
        self.undo_stack
            .push(std::mem::replace(&mut self.entries, next));
        self.last_clicked = None;
        true
    }

    /// 返回与 `entries` 等长的标记：哪些页脱离了剩余页的自然升序（即被调序）。
    /// 单纯移除页面不会让后续页都变成「已调序」。
    pub fn reordered_flags(&self) -> Vec<bool> {
        let n = self.entries.len();
        if self.entries.windows(2).all(|w| w[0].source_index < w[1].source_index) {
            return vec![false; n];
        }
        let mut tails: Vec<usize> = Vec::with_capacity(n);
        let mut prev = vec![usize::MAX; n];
        for (i, page) in self.entries.iter().enumerate() {
            let key = page.source_index;
            let pos = tails.partition_point(|&idx| self.entries[idx].source_index < key);
            if pos > 0 {
                prev[i] = tails[pos - 1];
            }
            if pos == tails.len() {
                tails.push(i);
            } else {
                tails[pos] = i;
            }
        }
        let mut reordered = vec![true; n];
        let mut cur = *tails.last().unwrap();
        while cur != usize::MAX {
            reordered[cur] = false;
            cur = prev[cur];
        }
        reordered
    }

    /// 导出范围：有勾选导出所选页；无勾选但整理过导出全部剩余页；否则无可导出内容。
    pub fn export_scope(&self) -> ExportScope {
        if self.entries.iter().any(|page| page.selected) {
            ExportScope::Selected
        } else if self.is_modified() {
            ExportScope::Remaining
        } else {
            ExportScope::Nothing
        }
    }

    /// 将要导出的页在当前页序中的位置。
    pub fn export_slots(&self) -> Vec<usize> {
        match self.export_scope() {
            ExportScope::Selected => (0..self.entries.len())
                .filter(|&slot| self.entries[slot].selected)
                .collect(),
            ExportScope::Remaining => (0..self.entries.len()).collect(),
            ExportScope::Nothing => Vec::new(),
        }
    }

    pub fn export_pages(&self) -> Vec<ExportPage> {
        self.export_slots()
            .into_iter()
            .map(|slot| {
                let page = self.entries[slot];
                ExportPage {
                    source_page: (page.source_index + 1) as u32,
                    rotation: page.rotation,
                }
            })
            .collect()
    }

    /// 已移除页的原始序号（升序）。
    pub fn removed_sources(&self) -> Vec<usize> {
        let mut present = vec![false; self.source_count];
        for page in &self.entries {
            if let Some(flag) = present.get_mut(page.source_index) {
                *flag = true;
            }
        }
        (0..self.source_count).filter(|&s| !present[s]).collect()
    }

    /// 恢复单个已移除页，作为一次新操作入栈，不影响之后做过的其它整理。
    pub fn restore(&mut self, source_index: usize) -> bool {
        if source_index >= self.source_count
            || self.entries.iter().any(|page| page.source_index == source_index)
        {
            return false;
        }
        self.push_undo();
        self.insert_restored(source_index);
        true
    }

    pub fn restore_all(&mut self) -> usize {
        let removed = self.removed_sources();
        if removed.is_empty() {
            return 0;
        }
        self.push_undo();
        for &source_index in &removed {
            self.insert_restored(source_index);
        }
        removed.len()
    }

    /// 插到原序号比它小的最大那页之后；若没有，则放在最前面。
    fn insert_restored(&mut self, source_index: usize) {
        let position = self
            .entries
            .iter()
            .enumerate()
            .filter(|(_, page)| page.source_index < source_index)
            .max_by_key(|(_, page)| page.source_index)
            .map_or(0, |(slot, _)| slot + 1);
        self.entries.insert(
            position,
            Page {
                source_index,
                selected: false,
                rotation: Rotation::Deg0,
            },
        );
        self.last_clicked = None;
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ExportScope {
    Nothing,
    Selected,
    Remaining,
}

/// 把页码压缩成区间，例如 [3,5,6,7,12] -> "3、5–7、12"。只合并按当前顺序连续递增的页。
pub fn format_ranges(pages: &[u32], separator: &str, dash: &str) -> String {
    let mut parts = Vec::new();
    let mut iter = pages.iter().copied().peekable();
    while let Some(start) = iter.next() {
        let mut end = start;
        while iter.peek() == Some(&(end + 1)) {
            end += 1;
            iter.next();
        }
        parts.push(if end == start {
            start.to_string()
        } else {
            format!("{start}{dash}{end}")
        });
    }
    parts.join(separator)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ranges_add_to_manual_selection_without_changing_page_order() {
        let mut pages = PageList::new(5);
        pages.entries[2].selected = true;
        assert_eq!(pages.add_range("3-4，1").unwrap(), 2);
        assert_eq!(pages.add_range("3,4").unwrap(), 0);
        assert!(pages.add_range("2,6").is_err());
        let selected: Vec<u32> = pages
            .export_pages()
            .into_iter()
            .map(|p| p.source_page)
            .collect();
        assert_eq!(selected, vec![1, 3, 4]);
    }

    #[test]
    fn reorder_rotate_remove_and_undo_redo_preserve_export_order() {
        let mut pages = PageList::new(4);
        assert!(!pages.is_modified());
        assert!(pages.export_pages().is_empty());

        // Move page 4 (slot 3) to the front (slot 0) and rotate it 90 CW.
        assert!(pages.move_page(3, 0));
        assert!(pages.rotate_at(0, true));
        assert!(pages.is_modified());
        assert!(pages.can_undo());

        // When modified with no explicit selection, export_pages yields all arranged pages.
        let exported = pages.export_pages();
        assert_eq!(
            exported,
            vec![
                ExportPage {
                    source_page: 4,
                    rotation: Rotation::Deg90
                },
                ExportPage {
                    source_page: 1,
                    rotation: Rotation::Deg0
                },
                ExportPage {
                    source_page: 2,
                    rotation: Rotation::Deg0
                },
                ExportPage {
                    source_page: 3,
                    rotation: Rotation::Deg0
                },
            ]
        );

        // Undo rotation, then redo it.
        assert!(pages.undo());
        assert_eq!(pages.entries[0].rotation, Rotation::Deg0);
        assert!(pages.can_redo());
        assert!(pages.redo());
        assert_eq!(pages.entries[0].rotation, Rotation::Deg90);

        // Shift-select slots 1..=2 and remove them.
        pages.toggle_at(1, false);
        pages.toggle_at(2, true);
        assert_eq!(pages.remove_selected(), 2);
        assert_eq!(pages.entries.len(), 2);
        assert_eq!(pages.entries[0].source_index, 3);
        assert_eq!(pages.entries[1].source_index, 2);

        // Single-page removal is also undoable.
        assert!(pages.remove_at(0));
        assert_eq!(pages.entries.len(), 1);
        assert!(pages.undo());
        assert_eq!(pages.entries.len(), 2);

        // Reset restores initial 4 pages, and undo brings the edited state back.
        assert!(pages.reset());
        assert!(!pages.is_modified());
        assert_eq!(pages.entries.len(), 4);
        assert!(pages.undo());
        assert_eq!(pages.entries.len(), 2);
    }

    #[test]
    fn batch_selection_is_undoable() {
        let mut pages = PageList::new(4);
        pages.toggle_at(1, false);
        pages.toggle_at(3, false);
        assert!(pages.select_all(false));
        assert_eq!(pages.selected_count(), 0);
        assert!(pages.undo());
        assert_eq!(pages.selected_count(), 2);
        assert!(pages.invert_selection());
        assert!(pages.entries[0].selected && !pages.entries[1].selected);
        assert!(pages.undo());
        assert!(pages.entries[1].selected);
        // 无变化的批量操作不产生历史。
        assert!(!PageList::new(2).select_all(false));
    }

    #[test]
    fn restore_single_removed_page_keeps_later_edits() {
        let mut pages = PageList::new(5);
        assert!(pages.remove_at(1)); // 移除原第 2 页
        assert!(pages.move_page(3, 0)); // 原第 5 页移到最前
        assert!(pages.rotate_at(0, true));
        assert_eq!(pages.removed_sources(), vec![1]);
        assert!(pages.restore(1));
        let order: Vec<usize> = pages.entries.iter().map(|p| p.source_index).collect();
        assert_eq!(order, vec![4, 0, 1, 2, 3]);
        assert_eq!(pages.entries[0].rotation, Rotation::Deg90);
        assert!(pages.removed_sources().is_empty());
        assert!(!pages.restore(1));
        assert!(pages.undo());
        assert_eq!(pages.removed_sources(), vec![1]);

        assert!(pages.remove_at(0));
        assert_eq!(pages.restore_all(), 2);
        let order: Vec<usize> = pages.entries.iter().map(|p| p.source_index).collect();
        assert_eq!(order, vec![0, 1, 2, 3, 4]);
    }

    #[test]
    fn export_scope_and_range_formatting() {
        let mut pages = PageList::new(4);
        assert_eq!(pages.export_scope(), ExportScope::Nothing);
        pages.toggle_at(2, false);
        assert_eq!(pages.export_scope(), ExportScope::Selected);
        assert_eq!(pages.export_slots(), vec![2]);
        pages.select_all(false);
        pages.remove_at(0);
        assert_eq!(pages.export_scope(), ExportScope::Remaining);
        assert_eq!(format_ranges(&[3, 5, 6, 7, 12, 2], "、", "–"), "3、5–7、12、2");
        assert_eq!(format_ranges(&[], ",", "-"), "");
    }

    #[test]
    fn removing_pages_does_not_mark_following_pages_as_reordered() {
        let mut pages = PageList::new(6);
        assert_eq!(pages.reordered_flags(), vec![false; 6]);

        // 删除原第 1 页和原第 4 页后，剩余页仍保持自然升序，不应标为已调序。
        assert!(pages.remove_at(0));
        assert!(pages.remove_at(2));
        assert_eq!(pages.reordered_flags(), vec![false; 4]);

        // 把最后一页拖到最前，只有它本身标为已调序。
        assert!(pages.move_page(3, 0));
        assert_eq!(pages.reordered_flags(), vec![true, false, false, false]);
    }

    #[test]
    fn has_unsaved_edits_tracks_edits_undo_reset_and_export_snapshots() {
        let mut pages = PageList::new(4);
        assert!(!pages.has_unsaved_edits());

        // 仅勾选页面不构成未保存整理修改。
        pages.toggle_at(0, false);
        assert!(!pages.is_modified());
        assert!(!pages.has_unsaved_edits());
        pages.select_all(false);

        // 旋转后为未保存状态，撤销回原状后恢复干净。
        assert!(pages.rotate_at(1, true));
        assert!(pages.is_modified());
        assert!(pages.has_unsaved_edits());
        assert!(pages.undo());
        assert!(!pages.is_modified());
        assert!(!pages.has_unsaved_edits());

        // 调序与移除均触发未保存状态；仅导出部分勾选页时仍保持未保存。
        assert!(pages.move_page(3, 0));
        assert!(pages.remove_at(2));
        assert!(pages.has_unsaved_edits());

        pages.toggle_at(0, false);
        let partial = pages.export_pages();
        assert_eq!(partial.len(), 1);
        assert!(!pages.mark_exported(&partial));
        assert!(pages.has_unsaved_edits());

        // 导出当前全部页后清除未保存标记，同时保持 is_modified 为 true。
        pages.select_all(false);
        let full = pages.export_pages();
        assert_eq!(full.len(), 3);
        assert!(pages.mark_exported(&full));
        assert!(pages.is_modified());
        assert!(!pages.has_unsaved_edits());

        // 已导出后再勾选/取消勾选仍不视为未保存；继续旋转后重新变脏，撤销回已导出快照后再次干净。
        pages.toggle_at(0, false);
        assert!(!pages.has_unsaved_edits());
        assert!(pages.rotate_at(0, true));
        assert!(pages.has_unsaved_edits());
        assert!(pages.undo());
        assert!(!pages.has_unsaved_edits());

        // 继续修改后点击「恢复原状」清空修改，不再有未保存编辑；撤销恢复则回到未保存状态。
        assert!(pages.rotate_at(1, false));
        assert!(pages.has_unsaved_edits());
        assert!(pages.reset());
        assert!(!pages.is_modified());
        assert!(!pages.has_unsaved_edits());
        assert!(pages.undo());
        assert!(pages.has_unsaved_edits());
    }
}
