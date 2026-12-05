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
}

impl PageList {
    pub fn new(count: usize) -> Self {
        Self {
            entries: Self::initial_entries(count),
            source_count: count,
            undo_stack: Vec::new(),
            redo_stack: Vec::new(),
            last_clicked: None,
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

    pub fn select_all(&mut self, selected: bool) {
        for page in &mut self.entries {
            page.selected = selected;
        }
        if !selected {
            self.last_clicked = None;
        }
    }

    pub fn invert_selection(&mut self) {
        for page in &mut self.entries {
            page.selected = !page.selected;
        }
    }

    pub fn add_range(&mut self, text: &str) -> Result<usize, String> {
        let numbers = extract::parse_pages(text, self.entries.len())?;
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

    pub fn export_pages(&self) -> Vec<ExportPage> {
        let selected: Vec<_> = self
            .entries
            .iter()
            .filter(|page| page.selected)
            .map(|page| ExportPage {
                source_page: (page.source_index + 1) as u32,
                rotation: page.rotation,
            })
            .collect();
        if !selected.is_empty() {
            return selected;
        }
        if self.is_modified() {
            return self
                .entries
                .iter()
                .map(|page| ExportPage {
                    source_page: (page.source_index + 1) as u32,
                    rotation: page.rotation,
                })
                .collect();
        }
        Vec::new()
    }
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
}
