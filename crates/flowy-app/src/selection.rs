use std::collections::BTreeSet;

#[derive(Default)]
pub(crate) struct Selection {
    rows: BTreeSet<usize>,
    anchor: Option<usize>,
}

impl Selection {
    pub fn click(&mut self, index: usize, count: usize, control: bool, shift: bool) {
        if index >= count {
            return;
        }
        if shift {
            let anchor = self.anchor.filter(|a| *a < count).unwrap_or(index);
            if !control {
                self.rows.clear();
            }
            self.rows.extend(anchor.min(index)..=anchor.max(index));
            self.anchor = Some(anchor);
        } else {
            self.anchor = Some(index);
            if !control {
                self.rows.clear();
            }
            if !self.rows.remove(&index) {
                self.rows.insert(index);
            }
        }
    }

    pub fn select_all(&mut self, count: usize) {
        self.rows = (0..count).collect();
        self.anchor = self.anchor.filter(|a| *a < count);
    }

    pub fn clear(&mut self) {
        *self = Self::default();
    }

    pub fn rows(&self) -> &BTreeSet<usize> {
        &self.rows
    }

    pub fn anchor(&self) -> Option<usize> {
        self.anchor
    }

    /// Satırları liste değiştikten sonraki yerleriyle yeniden kurar.
    pub fn restore(&mut self, rows: BTreeSet<usize>, anchor: Option<usize>) {
        self.rows = rows;
        self.anchor = anchor;
    }

    pub fn mask(&self, count: usize) -> Vec<bool> {
        (0..count).map(|i| self.rows.contains(&i)).collect()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn toggle_and_range_keep_the_click_anchor() {
        let mut selection = Selection::default();
        selection.click(3, 6, false, false);
        selection.click(1, 6, true, false);
        selection.click(3, 6, true, false);
        assert_eq!(selection.mask(6), [false, true, false, false, false, false]);
        selection.click(5, 6, false, true);
        assert_eq!(selection.mask(6), [false, false, false, true, true, true]);
        selection.click(1, 6, false, true);
        assert_eq!(selection.mask(6), [false, true, true, true, false, false]);
        selection.click(5, 6, true, true);
        assert_eq!(selection.mask(6), [false, true, true, true, true, true]);
    }

    #[test]
    fn shift_range_after_select_all_and_ctrl_click() {
        let mut selection = Selection::default();
        selection.select_all(7);
        selection.click(4, 7, true, false);
        selection.click(2, 7, false, true);
        assert_eq!(
            selection.rows().iter().copied().collect::<Vec<_>>(),
            [2, 3, 4]
        );
        selection.click(6, 7, true, true);
        assert_eq!(
            selection.rows().iter().copied().collect::<Vec<_>>(),
            [2, 3, 4, 5, 6]
        );
    }

    #[test]
    fn select_all_clear_and_validate_indices() {
        let mut selection = Selection::default();
        selection.select_all(3);
        assert_eq!(selection.mask(3), [true; 3]);
        selection.click(3, 3, false, false);
        assert_eq!(selection.mask(3), [true; 3]);
        selection.clear();
        assert_eq!(selection.mask(3), [false; 3]);
        selection.click(2, 3, false, true);
        assert_eq!(selection.mask(3), [false, false, true]);
    }
}
