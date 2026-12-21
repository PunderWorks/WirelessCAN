//! A fixed-capacity FIFO with removal by index, for the queues. No heap.

/// Up to `N` items in insertion order.
#[derive(Clone, Debug)]
pub struct Ring<T: Copy + Default, const N: usize> {
    items: [T; N],
    head: usize,
    len: usize,
}

impl<T: Copy + Default, const N: usize> Default for Ring<T, N> {
    fn default() -> Self {
        Self::new()
    }
}

impl<T: Copy + Default, const N: usize> Ring<T, N> {
    pub fn new() -> Self {
        Self {
            items: [T::default(); N],
            head: 0,
            len: 0,
        }
    }

    pub fn len(&self) -> usize {
        self.len
    }

    pub fn is_empty(&self) -> bool {
        self.len == 0
    }

    pub fn is_full(&self) -> bool {
        self.len == N
    }

    /// Appends `item`; gives it back if the ring is full.
    pub fn push(&mut self, item: T) -> Result<(), T> {
        if self.is_full() {
            return Err(item);
        }
        self.items[(self.head + self.len) % N] = item;
        self.len += 1;
        Ok(())
    }

    /// The `i`th oldest item.
    pub fn get(&self, i: usize) -> Option<&T> {
        (i < self.len).then(|| &self.items[(self.head + i) % N])
    }

    pub fn front(&self) -> Option<&T> {
        self.get(0)
    }

    pub fn pop(&mut self) -> Option<T> {
        self.remove(0)
    }

    /// Removes the `i`th oldest item, keeping the order of the rest.
    pub fn remove(&mut self, i: usize) -> Option<T> {
        if i >= self.len {
            return None;
        }
        let item = self.items[(self.head + i) % N];
        if i == 0 {
            self.head = (self.head + 1) % N;
        } else {
            for j in i..self.len - 1 {
                self.items[(self.head + j) % N] = self.items[(self.head + j + 1) % N];
            }
        }
        self.len -= 1;
        Some(item)
    }

    pub fn clear(&mut self) {
        self.head = 0;
        self.len = 0;
    }

    pub fn iter(&self) -> impl Iterator<Item = &T> {
        (0..self.len).map(move |i| &self.items[(self.head + i) % N])
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn is_first_in_first_out_and_wraps() {
        let mut r: Ring<u8, 3> = Ring::new();
        assert!(r.is_empty());
        for round in 0..5u8 {
            r.push(round).unwrap();
            r.push(round + 10).unwrap();
            assert_eq!(r.pop(), Some(round));
            assert_eq!(r.pop(), Some(round + 10));
        }
        assert_eq!(r.pop(), None);
    }

    #[test]
    fn refuses_when_full() {
        let mut r: Ring<u8, 2> = Ring::new();
        r.push(1).unwrap();
        r.push(2).unwrap();
        assert!(r.is_full());
        assert_eq!(r.push(3), Err(3));
        assert_eq!(r.front(), Some(&1));
    }

    #[test]
    fn removes_from_the_middle_in_order() {
        let mut r: Ring<u8, 4> = Ring::new();
        // Start past the array's end so the removal wraps.
        r.push(0).unwrap();
        r.push(0).unwrap();
        r.pop();
        r.pop();
        for v in 1..=4 {
            r.push(v).unwrap();
        }
        assert_eq!(r.remove(1), Some(2));
        assert_eq!(r.iter().copied().collect::<Vec<_>>(), [1, 3, 4]);
        assert_eq!(r.remove(5), None);
        assert_eq!(r.get(2), Some(&4));
        assert_eq!(r.get(3), None);
        r.clear();
        assert_eq!(r.len(), 0);
    }
}
