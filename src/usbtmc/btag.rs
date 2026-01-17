//! bTag generation for USBTMC protocol.

use std::sync::atomic::{AtomicU8, Ordering};

/// Thread-safe bTag generator.
///
/// Per USBTMC spec:
/// - bTag must be different from the previous bTag
/// - bTag should be incremented by 1 each time
/// - bTag must be non-zero (values 1-255)
/// - bTag wraps from 255 to 1 (skipping 0)
#[derive(Debug)]
pub struct BTagGenerator {
    current: AtomicU8,
}

impl BTagGenerator {
    /// Create a new bTag generator.
    pub const fn new() -> Self {
        Self {
            current: AtomicU8::new(0),
        }
    }

    /// Get the next bTag value.
    pub fn next(&self) -> u8 {
        loop {
            let current = self.current.load(Ordering::Relaxed);
            let next = if current == 255 { 1 } else { current + 1 };

            if self
                .current
                .compare_exchange(current, next, Ordering::SeqCst, Ordering::Relaxed)
                .is_ok()
            {
                return next;
            }
        }
    }

    /// Get current bTag without incrementing (for abort operations).
    pub fn current(&self) -> u8 {
        let val = self.current.load(Ordering::SeqCst);
        if val == 0 { 1 } else { val }
    }
}

impl Default for BTagGenerator {
    fn default() -> Self {
        Self::new()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_btag_sequence() {
        let generator = BTagGenerator::new();
        assert_eq!(generator.next(), 1);
        assert_eq!(generator.next(), 2);
        assert_eq!(generator.next(), 3);
    }

    #[test]
    fn test_btag_wrap() {
        let generator = BTagGenerator::new();
        // Set to 255
        for _ in 0..255 {
            generator.next();
        }
        assert_eq!(generator.current(), 255);
        assert_eq!(generator.next(), 1); // Should wrap to 1
    }

    #[test]
    fn test_btag_never_zero() {
        let generator = BTagGenerator::new();
        for _ in 0..1000 {
            assert_ne!(generator.next(), 0);
        }
    }
}
