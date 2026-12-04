// Copyright (c) Aptos Foundation
// Licensed pursuant to the Innovation-Enabling Source Code License, available at https://github.com/aptos-labs/aptos-core/blob/main/LICENSE

//! Checked byte offsets for frame and value layouts bounded by `u32::MAX`.

use crate::{
    align::checked_align_up_u32,
    error::{ExecutionErrorKind, IntoExecutionError},
};
use thiserror::Error;

/// A size or offset that does not fit in `u32`.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct TooLarge;

/// Places values in order at their requested alignments.
///
/// For each successful [`Self::place`], `offset + size` fits in `u32`.
pub struct LayoutCursor {
    end: u32,
    max_align: u32,
}

impl LayoutCursor {
    /// A cursor at offset 0.
    #[inline]
    pub fn new() -> Self {
        Self::starting_at(0)
    }

    /// A cursor at offset `base`.
    #[inline]
    pub fn starting_at(base: u32) -> Self {
        Self {
            end: base,
            max_align: 1,
        }
    }

    /// Aligns the current end, places `size` bytes there, and returns their start
    /// offset. Overflow leaves both the end and maximum alignment unchanged.
    ///
    /// **Pre-condition:** `align` is non-zero and is a power of two.
    #[inline]
    pub fn place(&mut self, size: u32, align: u32) -> Result<u32, TooLarge> {
        let offset = checked_align_up_u32(self.end, align).ok_or(TooLarge)?;
        let end = offset.checked_add(size).ok_or(TooLarge)?;
        self.end = end;
        self.max_align = self.max_align.max(align);
        Ok(offset)
    }

    /// Rounds the end up to a multiple of `align` and returns it.
    /// Padding preserves [`Self::max_align`]. Overflow leaves the cursor unchanged.
    ///
    /// **Pre-condition:** `align` is non-zero and is a power of two.
    #[inline]
    pub fn align_to(&mut self, align: u32) -> Result<u32, TooLarge> {
        self.end = checked_align_up_u32(self.end, align).ok_or(TooLarge)?;
        Ok(self.end)
    }

    /// Current end offset, including alignment padding.
    #[inline]
    pub fn end(&self) -> u32 {
        self.end
    }

    /// Largest alignment among the values placed so far, or 1 before the first successful `place`.
    #[inline]
    pub fn max_align(&self) -> u32 {
        self.max_align
    }
}

impl Default for LayoutCursor {
    fn default() -> Self {
        Self::new()
    }
}

/// A size limit exceeded while laying out a function frame or a value.
#[derive(Debug, Error)]
pub enum LayoutLimitError {
    #[error("function frame is too large")]
    FrameTooLarge,
    #[error("type is too large")]
    TypeTooLarge,
}

impl IntoExecutionError for LayoutLimitError {
    fn kind(&self) -> ExecutionErrorKind {
        match self {
            LayoutLimitError::FrameTooLarge | LayoutLimitError::TypeTooLarge => {
                ExecutionErrorKind::RuntimeLimitExceeded
            },
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn value_ending_at_u32_max_fits() {
        let mut cursor = LayoutCursor::new();
        assert_eq!(cursor.place(u32::MAX, 1), Ok(0));
        assert_eq!(cursor.end(), u32::MAX);

        let mut cursor = LayoutCursor::starting_at(8);
        assert_eq!(cursor.place(u32::MAX - 8, 8), Ok(8));
        assert_eq!(cursor.end(), u32::MAX);
    }

    #[test]
    fn value_one_byte_past_u32_max_does_not_fit() {
        let mut cursor = LayoutCursor::starting_at(8);
        assert_eq!(cursor.place(u32::MAX - 7, 8), Err(TooLarge));

        let mut cursor = LayoutCursor::new();
        assert_eq!(cursor.place(u32::MAX, 1), Ok(0));
        assert_eq!(cursor.place(1, 1), Err(TooLarge));
        // A zero-sized value still fits at the very end.
        assert_eq!(cursor.place(0, 1), Ok(u32::MAX));
    }

    #[test]
    fn alignment_rounding_that_overflows_does_not_fit() {
        // The end is `u32::MAX - 6`, so rounding it up to 8 gives 2^32.
        let mut cursor = LayoutCursor::starting_at(u32::MAX - 6);
        assert_eq!(cursor.place(0, 8), Err(TooLarge));
        assert_eq!(cursor.align_to(8), Err(TooLarge));
        assert_eq!(cursor.place(6, 1), Ok(u32::MAX - 6));
        assert_eq!(cursor.end(), u32::MAX);
    }

    #[test]
    fn starting_at_near_the_top() {
        let base = u32::MAX - 15;
        let mut cursor = LayoutCursor::starting_at(base);
        assert_eq!(cursor.end(), base);
        assert_eq!(cursor.place(8, 8), Ok(base));
        assert_eq!(cursor.place(1, 1), Ok(base + 8));
        // Rounds `base + 9` up to `base + 16`, which is 2^32.
        assert_eq!(cursor.place(1, 8), Err(TooLarge));
        assert_eq!(cursor.place(5, 2), Ok(base + 10));
        assert_eq!(cursor.end(), u32::MAX);
    }

    #[test]
    fn tracks_max_align_of_placed_values_only() {
        let mut cursor = LayoutCursor::new();
        assert_eq!(cursor.max_align(), 1);
        assert_eq!(cursor.place(1, 1), Ok(0));
        assert_eq!(cursor.place(4, 4), Ok(4));
        assert_eq!(cursor.place(2, 2), Ok(8));
        assert_eq!(cursor.max_align(), 4);
        assert_eq!(cursor.align_to(8), Ok(16));
        assert_eq!(cursor.max_align(), 4);
        assert_eq!(cursor.place(8, 8), Ok(16));
        assert_eq!(cursor.max_align(), 8);
        assert_eq!(cursor.end(), 24);
    }

    #[test]
    fn failed_place_leaves_cursor_unchanged() {
        let mut cursor = LayoutCursor::starting_at(u32::MAX - 15);
        assert_eq!(cursor.place(1, 1), Ok(u32::MAX - 15));
        let (end, max_align) = (cursor.end(), cursor.max_align());

        // Alignment fits, but adding the value size overflows.
        assert_eq!(cursor.place(u32::MAX, 8), Err(TooLarge));
        assert_eq!((cursor.end(), cursor.max_align()), (end, max_align));

        // Padding alone would overflow.
        assert_eq!(cursor.place(0, 32), Err(TooLarge));
        assert_eq!(cursor.align_to(32), Err(TooLarge));
        assert_eq!((cursor.end(), cursor.max_align()), (end, max_align));
    }

    #[test]
    fn align_to_rounds_the_end() {
        let mut cursor = LayoutCursor::starting_at(9);
        assert_eq!(cursor.align_to(8), Ok(16));
        assert_eq!(cursor.align_to(8), Ok(16));
        assert_eq!(cursor.end(), 16);
        assert_eq!(cursor.max_align(), 1);
    }
}
