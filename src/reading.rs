use std::ops::Range;

#[derive(Debug, Default, Clone, Copy)]
pub struct Position {
    pub page: usize,
    pub double: bool,
}

impl Position {
    pub fn set(&mut self, page: usize, count: usize) {
        self.page = page.min(count.saturating_sub(1));
        if self.double && self.page > 0 {
            self.page = 1 + (self.page - 1) / 2 * 2;
        }
    }
    pub fn next(&mut self, count: usize) {
        let step = if self.double && self.page > 0 { 2 } else { 1 };
        self.set(self.page.saturating_add(step), count);
    }
    pub fn previous(&mut self, count: usize) {
        let step = if self.double && self.page > 1 { 2 } else { 1 };
        self.set(self.page.saturating_sub(step), count);
    }
    pub fn pages(&self, count: usize) -> Vec<usize> {
        self.page_range(count).collect()
    }

    pub fn page_range(&self, count: usize) -> Range<usize> {
        let spread = self.double && self.page > 0 && self.page + 1 < count;
        self.page..self.page + 1 + usize::from(spread)
    }
}
