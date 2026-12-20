use std::collections::VecDeque;

/// Trait for measuring approximate heap footprint of items stored in a `BoundedRing`.
pub trait HeapSize {
    fn approx_bytes(&self) -> usize;
}

/// Strictly bounded ring buffer enforcing BOTH an item limit and a hard byte budget.
/// Guarantees runaway agent logs or high-frequency events can never cause unbounded RSS growth.
#[derive(Debug)]
pub struct BoundedRing<T: HeapSize> {
    items: VecDeque<(T, usize)>,
    max_items: usize,
    max_bytes: usize,
    used_bytes: usize,
    dropped_count: u64,
}

impl<T: HeapSize> BoundedRing<T> {
    pub fn new(max_items: usize, max_bytes: usize) -> Self {
        Self {
            items: VecDeque::with_capacity(max_items.min(256)),
            max_items: max_items.max(1),
            max_bytes: max_bytes.max(1024),
            used_bytes: 0,
            dropped_count: 0,
        }
    }

    pub fn push(&mut self, item: T) {
        let size = item.approx_bytes().max(std::mem::size_of::<T>());
        while self.items.len() >= self.max_items
            || (!self.items.is_empty() && self.used_bytes.saturating_add(size) > self.max_bytes)
        {
            if let Some((_, evicted_size)) = self.items.pop_front() {
                self.used_bytes = self.used_bytes.saturating_sub(evicted_size);
                self.dropped_count += 1;
            }
        }
        self.used_bytes = self.used_bytes.saturating_add(size);
        self.items.push_back((item, size));
    }

    pub fn iter(&self) -> impl Iterator<Item = &T> {
        self.items.iter().map(|(item, _)| item)
    }

    pub fn recent(&self, limit: usize) -> Vec<&T> {
        let len = self.items.len();
        let skip = len.saturating_sub(limit);
        self.items.iter().skip(skip).map(|(item, _)| item).collect()
    }

    pub fn len(&self) -> usize {
        self.items.len()
    }

    pub fn is_empty(&self) -> bool {
        self.items.is_empty()
    }

    pub fn used_bytes(&self) -> usize {
        self.used_bytes
    }

    pub fn max_bytes(&self) -> usize {
        self.max_bytes
    }

    pub fn dropped_count(&self) -> u64 {
        self.dropped_count
    }

    pub fn clear(&mut self) {
        self.items.clear();
        self.used_bytes = 0;
    }
}

impl HeapSize for ace_protocol::LogEntry {
    fn approx_bytes(&self) -> usize {
        std::mem::size_of::<Self>()
            + self.source.capacity()
            + self.level.capacity()
            + self.message.capacity()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    struct Blob(String);
    impl HeapSize for Blob {
        fn approx_bytes(&self) -> usize {
            std::mem::size_of::<Self>() + self.0.len()
        }
    }

    #[test]
    fn enforces_hard_byte_ceiling() {
        let mut ring = BoundedRing::new(1000, 2048);
        for i in 0..200 {
            ring.push(Blob(format!("{i:0>200}")));
        }
        assert!(ring.used_bytes() <= 2048);
        assert!(ring.dropped_count() > 150);
        assert!(!ring.is_empty());
    }
}
