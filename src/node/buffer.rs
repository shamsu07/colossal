//! Application frame buffers share an allocation budget across all connections.
//! Count capacity, including space retained for the next frame.

use std::cell::Cell;
use std::collections::VecDeque;
use std::rc::Rc;

/// Separate pools keep output congestion from consuming the input allowance.
const POOL: usize = 128 << 20;
const RETAIN: usize = 16 << 10;

#[derive(Clone)]
pub(super) struct Pool(Rc<Cell<usize>>);

impl Pool {
    pub(super) fn new() -> Self {
        Self(Rc::new(Cell::new(POOL)))
    }

    pub(super) fn buffer(&self) -> Buffer {
        Buffer {
            bytes: VecDeque::new(),
            pool: self.clone(),
        }
    }
}

/// A ring, so that a long buffer taken in small pieces never moves what is left.
pub(super) struct Buffer {
    bytes: VecDeque<u8>,
    pool: Pool,
}

impl Buffer {
    pub(super) fn len(&self) -> usize {
        self.bytes.len()
    }

    /// The first bytes. More may follow once these are consumed.
    pub(super) fn front(&self) -> &[u8] {
        self.bytes.as_slices().0
    }

    pub(super) fn all(&mut self) -> &[u8] {
        self.bytes.make_contiguous()
    }

    /// Refuse the connection before growing past either limit. Reserve geometrically
    /// so receiving one large frame in many small pieces stays linear.
    pub(super) fn append(&mut self, bytes: &[u8], limit: usize) -> bool {
        let needed = self.bytes.len().saturating_add(bytes.len());
        if needed > limit {
            return false;
        }
        let old = self.bytes.capacity();
        if needed > old {
            let free = self.pool.0.get();
            if needed - old > free {
                return false;
            }
            let next = needed.max(old * 2).min(limit).min(free + old);
            if self
                .bytes
                .try_reserve_exact(next - self.bytes.len())
                .is_err()
            {
                return false;
            }
            if self.bytes.capacity() > free + old {
                self.bytes = VecDeque::new();
                self.pool.0.set(free + old);
                return false;
            }
            self.pool.0.set(free + old - self.bytes.capacity());
        }
        self.bytes.extend(bytes);
        true
    }

    pub(super) fn consume(&mut self, count: usize) {
        self.bytes.drain(..count);
        let old = self.bytes.capacity();
        if old > RETAIN && self.bytes.len() < old / 4 {
            self.bytes.shrink_to_fit();
            self.pool
                .0
                .set(self.pool.0.get() + old - self.bytes.capacity());
        }
    }
}

impl Drop for Buffer {
    fn drop(&mut self) {
        self.pool.0.set(self.pool.0.get() + self.bytes.capacity());
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sockets_share_a_ceiling_and_return_unused_capacity() {
        let pool = Pool(Rc::new(Cell::new(RETAIN * 2)));
        let mut first = pool.buffer();
        let mut second = pool.buffer();
        assert!(first.append(&vec![0; RETAIN * 2], POOL));
        assert!(!second.append(&[1], POOL));
        first.consume(RETAIN * 2);
        assert!(second.append(&[1], POOL));
        assert!(!second.append(&[1], 1));
        drop(second);
        assert_eq!(pool.0.get(), RETAIN * 2);
    }

    #[test]
    fn consuming_leaves_the_rest_in_place_and_in_order() {
        let mut buffer = Pool::new().buffer();
        assert!(buffer.append(&[1; 48], POOL));
        let rest = buffer.front()[40..].as_ptr();
        buffer.consume(40);
        assert_eq!(buffer.front().as_ptr(), rest);
        // Wraps around the end of the ring.
        assert!(buffer.append(&[2; 24], POOL));
        assert_eq!(buffer.front(), [1; 8]);
        assert_eq!(buffer.all(), [[1; 8], [2; 8], [2; 8], [2; 8]].concat());
    }
}
