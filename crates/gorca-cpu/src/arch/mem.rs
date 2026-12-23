// SPDX-License-Identifier: GPL-3.0-or-later
//! `AlignedF32`: a 64-byte aligned, dynamically sized `f32` buffer with a safe API.
//!
//! Reason for the module-level `allow(unsafe_code)`: aligned allocation through
//! `std::alloc` (ADR-0027 CD-9 keeps every `unsafe` block in `gorca-cpu/src/arch/`; the
//! public API itself is safe and takes/returns ordinary slices). Kernels use unaligned loads
//! (`loadu`/`ld1`), so alignment is an optimisation for callers and never a precondition
//! (ADR-0038 section 2.2, CD-10).
#![allow(unsafe_code)]

use std::alloc::{Layout, alloc_zeroed, dealloc, handle_alloc_error};
use std::ops::{Deref, DerefMut};
use std::ptr::{self, NonNull};

/// A 64-byte aligned `Vec`-like buffer of `f32` values.
///
/// The memory is zero-initialised by [`AlignedF32::new`]; the buffer is always 64-byte aligned
/// (one cache line), so callers may use it as an aligned working set. Kernels accept plain
/// slices and never require the alignment.
#[derive(Debug)]
pub struct AlignedF32 {
    ptr: NonNull<f32>,
    len: usize,
}

// SAFETY: `AlignedF32` uniquely owns its allocation; sending it or sharing `&AlignedF32`
// (which hands out `&[f32]`) is as sound as `Vec<f32>`.
unsafe impl Send for AlignedF32 {}
// SAFETY: see `Send`.
unsafe impl Sync for AlignedF32 {}

impl AlignedF32 {
    /// Required alignment of the first element (one cache line).
    pub const ALIGN: usize = 64;

    fn layout(len: usize) -> Option<Layout> {
        let size = len.checked_mul(std::mem::size_of::<f32>())?;
        Layout::from_size_align(size, Self::ALIGN).ok()
    }

    /// A zeroed buffer of `len` floats. On an impossible allocation size (an overflow of
    /// `len * 4` bytes) the buffer is empty; use [`AlignedF32::try_new`] to detect that.
    #[must_use]
    pub fn new(len: usize) -> Self {
        Self::try_new(len).unwrap_or_else(Self::empty)
    }

    /// A zeroed buffer of `len` floats, or `None` when the byte count overflows.
    #[must_use]
    pub fn try_new(len: usize) -> Option<Self> {
        if len == 0 {
            return Some(Self::empty());
        }
        let layout = Self::layout(len)?;
        // SAFETY: `layout` has non-zero size (len > 0) and valid alignment; the returned
        // pointer is either null (handled below) or a fresh allocation of `layout`.
        let raw = unsafe { alloc_zeroed(layout) };
        // SAFETY: `layout` asks for 64-byte alignment, so the returned block is aligned for f32.
        #[allow(clippy::cast_ptr_alignment)]
        let Some(ptr) = NonNull::new(raw.cast::<f32>()) else {
            handle_alloc_error(layout);
        };
        Some(Self { ptr, len })
    }

    /// An empty buffer. Its pointer is aligned to [`AlignedF32::ALIGN`], and it allocates
    /// nothing.
    #[must_use]
    pub fn empty() -> Self {
        Self {
            // SAFETY: a non-null, 64-byte aligned address; a `len` of 0 slice never dereferences it.
            ptr: unsafe { NonNull::new_unchecked(ptr::without_provenance_mut(Self::ALIGN)) },
            len: 0,
        }
    }

    /// Copy `src` into a new aligned buffer.
    #[must_use]
    pub fn from_slice(src: &[f32]) -> Self {
        let mut out = Self::new(src.len());
        out.as_mut_slice().copy_from_slice(src);
        out
    }

    /// Number of floats.
    #[must_use]
    pub fn len(&self) -> usize {
        self.len
    }

    /// Whether the buffer has no floats.
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.len == 0
    }

    /// The floats as a slice.
    #[must_use]
    pub fn as_slice(&self) -> &[f32] {
        // SAFETY: `ptr` is non-null and aligned to `ALIGN` (hence to `f32`); `len` elements
        // are allocated and initialised by the constructor.
        unsafe { std::slice::from_raw_parts(self.ptr.as_ptr(), self.len) }
    }

    /// The floats as a mutable slice.
    #[must_use]
    pub fn as_mut_slice(&mut self) -> &mut [f32] {
        // SAFETY: as `as_slice`; `&mut self` guarantees unique access.
        unsafe { std::slice::from_raw_parts_mut(self.ptr.as_ptr(), self.len) }
    }

    /// Whether the first element sits on a 64-byte boundary (true for an empty buffer).
    #[must_use]
    pub fn is_aligned(&self) -> bool {
        self.len == 0 || self.ptr.as_ptr().addr().is_multiple_of(Self::ALIGN)
    }
}

impl Default for AlignedF32 {
    fn default() -> Self {
        Self::empty()
    }
}

impl Clone for AlignedF32 {
    fn clone(&self) -> Self {
        Self::from_slice(self.as_slice())
    }
}

impl PartialEq for AlignedF32 {
    fn eq(&self, other: &Self) -> bool {
        self.as_slice() == other.as_slice()
    }
}

impl Drop for AlignedF32 {
    fn drop(&mut self) {
        if self.len == 0 {
            return;
        }
        if let Some(layout) = Self::layout(self.len) {
            // SAFETY: `self.ptr` was allocated by `alloc_zeroed` with this exact `layout`
            // (same `len` as at construction; `len` cannot change).
            unsafe { dealloc(self.ptr.as_ptr().cast::<u8>(), layout) };
        }
    }
}

impl Deref for AlignedF32 {
    type Target = [f32];

    fn deref(&self) -> &[f32] {
        self.as_slice()
    }
}

impl DerefMut for AlignedF32 {
    fn deref_mut(&mut self) -> &mut [f32] {
        self.as_mut_slice()
    }
}

impl AsRef<[f32]> for AlignedF32 {
    fn as_ref(&self) -> &[f32] {
        self.as_slice()
    }
}

impl AsMut<[f32]> for AlignedF32 {
    fn as_mut(&mut self) -> &mut [f32] {
        self.as_mut_slice()
    }
}

impl From<&[f32]> for AlignedF32 {
    fn from(src: &[f32]) -> Self {
        Self::from_slice(src)
    }
}

#[cfg(test)]
mod tests {
    #![allow(
        clippy::cast_precision_loss,
        clippy::cast_possible_truncation,
        clippy::cast_lossless,
        clippy::float_cmp
    )] // test fixtures and exact bit checks
    use super::*;

    #[test]
    fn alignment_and_zero_init() {
        for len in [0usize, 1, 2, 3, 7, 8, 15, 16, 17, 63, 64, 100, 1024] {
            let mut a = AlignedF32::new(len);
            assert_eq!(a.len(), len);
            assert_eq!(a.is_empty(), len == 0);
            assert!(a.is_aligned(), "len {len}");
            assert_eq!(a.as_slice().as_ptr().addr() % 64, 0, "len {len}");
            assert!(a.iter().all(|x| *x == 0.0));
            if len > 0 {
                a[len - 1] = 1.5;
                assert_eq!(a[len - 1], 1.5);
            }
        }
    }

    #[test]
    fn from_slice_clone_and_empty() {
        let src: Vec<f32> = (0..37).map(|i| i as f32 * 0.25).collect();
        let a = AlignedF32::from_slice(&src);
        assert_eq!(a.as_slice(), src.as_slice());
        assert!(a.is_aligned());
        let b = a.clone();
        assert_eq!(a, b);
        let e = AlignedF32::empty();
        assert!(e.is_empty());
        assert!(e.is_aligned());
        assert!(e.as_slice().is_empty());
        assert_eq!(e, AlignedF32::default());
        assert!(AlignedF32::try_new(usize::MAX).is_none());
    }
}
