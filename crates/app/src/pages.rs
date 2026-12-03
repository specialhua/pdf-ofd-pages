use crate::extract;
use std::collections::BTreeSet;

pub struct Page {
    pub source_index: usize,
    pub selected: bool,
}

#[derive(Default)]
pub struct PageList {
    pub entries: Vec<Page>,
}

impl PageList {
    pub fn new(count: usize) -> Self {
        Self {
            entries: (0..count)
                .map(|source_index| Page {
                    source_index,
                    selected: false,
                })
                .collect(),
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

    pub fn selected_pages(&self) -> BTreeSet<u32> {
        self.entries
            .iter()
            .filter(|page| page.selected)
            .map(|page| (page.source_index + 1) as u32)
            .collect()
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
        assert_eq!(pages.selected_pages(), [1, 3, 4].into());
    }
}
