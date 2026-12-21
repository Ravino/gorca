// SPDX-License-Identifier: GPL-3.0-or-later
//! liblouis wrapper (`dlopen`, `lou_translate` with positions) (ADR-0009 sections 3.2, 5.2).
//!
//! This file is allowed `unsafe` by ADR-0009 section 3.2. Ownership/threading: a [`Louis`]
//! owns one loaded `liblouis` handle and must stay on the single translation worker thread
//! (all `lou_*` calls happen there, per ADR section 8.2). Buffers passed to `lou_translate`
//! are allocated for exactly the lengths passed to the C call.

#![allow(unsafe_code)]

use std::ffi::{CString, c_char, c_int, c_void};

use gorca_braille::Cell;
use gorca_braille::present::{MAX_REGION_SCALARS, scalar_count};
use gorca_braille::state::UnavailableReason;
use gorca_braille::translate::{TranslateError, TranslateOut};

use super::ffi::{Dlopen, LibError, version_string};

/// liblouis `LOU_LOG_OFF` level (liblouis.h `logLevels`).
const LOU_LOG_OFF: c_int = 60000;

type LouVersionFn = unsafe extern "C" fn() -> *const c_char;
type LouCharSizeFn = unsafe extern "C" fn() -> c_int;
type LouCheckTableFn = unsafe extern "C" fn(*const c_char) -> c_int;
type LouTranslateFn = unsafe extern "C" fn(
    table_list: *const c_char,
    inbuf: *const c_void,
    inlen: *mut c_int,
    outbuf: *mut c_void,
    outlen: *mut c_int,
    typeform: *mut c_void,
    spacing: *mut c_char,
    output_pos: *mut c_int,
    input_pos: *mut c_int,
    cursor_pos: *mut c_int,
    mode: c_int,
) -> c_int;
type LouFreeFn = unsafe extern "C" fn();
type LouSetLogLevelFn = unsafe extern "C" fn(c_int);

/// Library load failure (maps to `UnavailableReason`).
#[derive(Clone, Debug, Eq, PartialEq)]
pub enum LoadError {
    /// `liblouis` could not be loaded.
    MissingLib,
    /// The library exists but its ABI/version is unsupported or a symbol is missing.
    AbiUnsupported(String),
}

impl LoadError {
    /// Map to the wire `UnavailableReason`.
    #[must_use]
    pub fn reason(&self) -> UnavailableReason {
        match self {
            LoadError::MissingLib => UnavailableReason::MissingLib,
            LoadError::AbiUnsupported(_) => UnavailableReason::AbiUnsupported,
        }
    }
}

/// A loaded `liblouis` library.
pub struct Louis {
    // Field order: symbols are called only while `_lib` is loaded; drop runs in declaration order.
    check_table_fn: LouCheckTableFn,
    translate_fn: LouTranslateFn,
    free_fn: LouFreeFn,
    version: String,
    char_size: u32,
    _lib: Dlopen,
}

impl std::fmt::Debug for Louis {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Louis")
            .field("version", &self.version)
            .field("char_size", &self.char_size)
            .finish_non_exhaustive()
    }
}

impl Louis {
    /// Load `liblouis.so.20` (fallback `liblouis.so`) and check its ABI.
    pub fn load() -> Result<Louis, LoadError> {
        let lib = Dlopen::open_first(&["liblouis.so.20", "liblouis.so"]).map_err(|e| match e {
            LibError::MissingLib => LoadError::MissingLib,
            LibError::MissingSymbol(s) => LoadError::AbiUnsupported(format!("missing {s}")),
        })?;
        let version_fn: LouVersionFn = lib
            .symbol("lou_version")
            .map_err(|e| LoadError::AbiUnsupported(format!("{e:?}")))?;
        let char_size_fn: LouCharSizeFn = lib
            .symbol("lou_charSize")
            .map_err(|e| LoadError::AbiUnsupported(format!("{e:?}")))?;
        let check_table_fn: LouCheckTableFn = lib
            .symbol("lou_checkTable")
            .map_err(|e| LoadError::AbiUnsupported(format!("{e:?}")))?;
        let translate_fn: LouTranslateFn = lib
            .symbol("lou_translate")
            .map_err(|e| LoadError::AbiUnsupported(format!("{e:?}")))?;
        let free_fn: LouFreeFn = lib
            .symbol("lou_free")
            .map_err(|e| LoadError::AbiUnsupported(format!("{e:?}")))?;
        let optional_log: Result<LouSetLogLevelFn, LibError> = lib.symbol("lou_setLogLevel");

        // SAFETY: `lou_version` takes no arguments and returns a static C string (or null).
        let raw_version = unsafe { version_fn() };
        let version = version_string(raw_version);
        if version.is_empty() {
            return Err(LoadError::AbiUnsupported("empty lou_version".to_owned()));
        }
        let major = version
            .split('.')
            .next()
            .and_then(|s| s.parse::<u32>().ok());
        if major != Some(3) {
            return Err(LoadError::AbiUnsupported(format!(
                "liblouis version {version}"
            )));
        }
        // SAFETY: `lou_charSize` takes no arguments and returns the compiled widechar size.
        let char_size_i = unsafe { char_size_fn() };
        let char_size = match char_size_i {
            2 | 4 => char_size_i.cast_unsigned(),
            other => {
                return Err(LoadError::AbiUnsupported(format!("lou_charSize {other}")));
            }
        };
        if let Ok(set_level) = optional_log {
            // SAFETY: `lou_setLogLevel` takes one integer enum value (LOU_LOG_OFF = 60000).
            // Silencing liblouis avoids error spam on bad user tables; the helper reports the
            // semantic result through `TableFallback` instead.
            unsafe {
                set_level(LOU_LOG_OFF);
            }
        }
        Ok(Louis {
            check_table_fn,
            translate_fn,
            free_fn,
            version,
            char_size,
            _lib: lib,
        })
    }

    /// `lou_version()` as reported by the loaded library (for example `3.33.0`).
    #[must_use]
    pub fn version(&self) -> &str {
        &self.version
    }

    /// `lou_checkTable`: true when the table exists and compiles.
    #[must_use]
    pub fn check_table(&self, table: &str) -> bool {
        let Ok(c_table) = CString::new(table) else {
            return false;
        };
        // SAFETY: `c_table` is a valid NUL-terminated string for the call; `lou_checkTable`
        // does not retain the pointer.
        let rc = unsafe { (self.check_table_fn)(c_table.as_ptr()) };
        rc != 0
    }

    /// Translate one region with `lou_translate` in `dotsIO` mode and position arrays.
    pub fn translate(
        &self,
        table: &str,
        text: &str,
        flags: u32,
        cursor: Option<u32>,
    ) -> Result<TranslateOut, TranslateError> {
        let scalar_len = scalar_count(text);
        if usize::try_from(scalar_len).unwrap_or(usize::MAX) > MAX_REGION_SCALARS {
            return Err(TranslateError::InputTooLarge {
                scalars: scalar_len,
            });
        }
        if text.is_empty() {
            return Ok(TranslateOut {
                src_len: 0,
                ..TranslateOut::default()
            });
        }
        let Ok(c_table) = CString::new(table) else {
            return Err(TranslateError::TableUnavailable {
                table: table.to_owned(),
            });
        };
        let encoded = encode_input(text, self.char_size);
        let src_len = u32::try_from(encoded.scalar_count).unwrap_or(u32::MAX);
        let in_units = encoded.units.len();
        let in_units_i = c_int::try_from(in_units)
            .map_err(|_| TranslateError::InputTooLarge { scalars: src_len })?;
        let mut out_cap_usize = in_units.saturating_mul(4).saturating_add(64).max(64);
        let mut result: Option<RawResult> = None;
        for _attempt in 0..3 {
            let out_cap_i = c_int::try_from(out_cap_usize)
                .map_err(|_| TranslateError::InputTooLarge { scalars: src_len })?;
            let mut cursor_in = match cursor {
                Some(c) => {
                    let ci = usize::try_from(c).unwrap_or(usize::MAX);
                    if ci < encoded.scalar_to_unit.len() {
                        c_int::try_from(encoded.scalar_to_unit[ci]).unwrap_or(c_int::MAX)
                    } else {
                        in_units_i
                    }
                }
                None => 0,
            };
            let mut output_pos = vec![0_i32; in_units];
            let mut input_pos = vec![0_i32; out_cap_usize];
            let mut outlen = out_cap_i;
            let mut inlen = in_units_i;
            let mode = c_int::try_from(flags).unwrap_or(c_int::MAX);
            let (words, rc) = if self.char_size == 4 {
                let inbuf: Vec<u32> = encoded.units.clone();
                let mut outbuf = vec![0_u32; out_cap_usize];
                // SAFETY: all buffers are valid for the lengths passed: `inbuf` holds
                // `inlen` u32 widechars, `outbuf` holds `outlen` u32 widechars, and the
                // position arrays hold `inlen`/`outlen` c_int entries. `c_table` is a
                // NUL-terminated string for the call. liblouis retains no pointer.
                let rc = unsafe {
                    (self.translate_fn)(
                        c_table.as_ptr(),
                        inbuf.as_ptr().cast(),
                        &raw mut inlen,
                        outbuf.as_mut_ptr().cast(),
                        &raw mut outlen,
                        std::ptr::null_mut(),
                        std::ptr::null_mut(),
                        output_pos.as_mut_ptr(),
                        input_pos.as_mut_ptr(),
                        &raw mut cursor_in,
                        mode,
                    )
                };
                let used = usize::try_from(outlen).unwrap_or(0).min(out_cap_usize);
                (outbuf[..used].to_vec(), rc)
            } else {
                let inbuf: Vec<u16> = encoded
                    .units
                    .iter()
                    .map(|u| u16::try_from(*u).unwrap_or(0))
                    .collect();
                let mut outbuf = vec![0_u16; out_cap_usize];
                // SAFETY: same buffer invariants as the 4-byte path, with 16-bit
                // widechars matching `lou_charSize() == 2`.
                let rc = unsafe {
                    (self.translate_fn)(
                        c_table.as_ptr(),
                        inbuf.as_ptr().cast(),
                        &raw mut inlen,
                        outbuf.as_mut_ptr().cast(),
                        &raw mut outlen,
                        std::ptr::null_mut(),
                        std::ptr::null_mut(),
                        output_pos.as_mut_ptr(),
                        input_pos.as_mut_ptr(),
                        &raw mut cursor_in,
                        mode,
                    )
                };
                let used = usize::try_from(outlen).unwrap_or(0).min(out_cap_usize);
                (outbuf[..used].iter().map(|u| u32::from(*u)).collect(), rc)
            };
            if rc == 0 {
                return Err(TranslateError::TableUnavailable {
                    table: table.to_owned(),
                });
            }
            let used = usize::try_from(outlen).unwrap_or(0);
            let full = outlen >= out_cap_i || used > out_cap_usize;
            result = Some(RawResult {
                out_len: words.len(),
                words,
                output_pos,
                input_pos,
                cursor_out: cursor_in,
            });
            if !full {
                break;
            }
            // The buffer may have been exactly filled; retry with a larger one and keep the
            // last successful result if the retry fails to grow the output.
            out_cap_usize = out_cap_usize.saturating_mul(2);
            if out_cap_usize > 1_000_000 {
                break;
            }
        }
        let Some(raw) = result else {
            return Err(TranslateError::TableUnavailable {
                table: table.to_owned(),
            });
        };
        convert_raw(&raw, &encoded, src_len, self.char_size, cursor.is_some())
    }
}

impl Drop for Louis {
    fn drop(&mut self) {
        // SAFETY: `lou_free` frees liblouis global state; this `Louis` is the sole owner on
        // its worker thread and no `lou_*` call runs after drop.
        unsafe {
            (self.free_fn)();
        }
    }
}

#[derive(Debug)]
struct RawResult {
    words: Vec<u32>,
    output_pos: Vec<c_int>,
    input_pos: Vec<c_int>,
    cursor_out: c_int,
    out_len: usize,
}

/// Input encoding with unit-to-scalar and scalar-to-unit maps.
#[derive(Debug)]
pub(crate) struct Encoded {
    /// Widechar code units (u32 values; UTF-16 units when `char_size == 2`).
    pub(crate) units: Vec<u32>,
    /// For each code unit: true when it is a UTF-16 low surrogate (continuation).
    pub(crate) unit_continuation: Vec<bool>,
    /// For each code unit: the scalar index it belongs to.
    pub(crate) unit_to_scalar: Vec<u32>,
    /// For each scalar: index of its first code unit.
    pub(crate) scalar_to_unit: Vec<u32>,
    /// Scalar count.
    pub(crate) scalar_count: usize,
}

/// Encode text as UTF-32 widechars (`char_size == 4`) or UTF-16 units (`char_size == 2`).
pub(crate) fn encode_input(text: &str, char_size: u32) -> Encoded {
    let mut units = Vec::new();
    let mut unit_continuation = Vec::new();
    let mut unit_to_scalar = Vec::new();
    let mut scalar_to_unit = Vec::new();
    let mut scalar_count = 0_usize;
    for ch in text.chars() {
        let si = u32::try_from(scalar_count).unwrap_or(u32::MAX);
        scalar_to_unit.push(u32::try_from(units.len()).unwrap_or(u32::MAX));
        if char_size == 2 {
            let mut buf = [0_u16; 2];
            let parts = ch.encode_utf16(&mut buf);
            for (idx, part) in parts.iter().enumerate() {
                units.push(u32::from(*part));
                unit_continuation.push(idx > 0);
                unit_to_scalar.push(si);
            }
        } else {
            units.push(ch as u32);
            unit_continuation.push(false);
            unit_to_scalar.push(si);
        }
        scalar_count += 1;
    }
    Encoded {
        units,
        unit_continuation,
        unit_to_scalar,
        scalar_to_unit,
        scalar_count,
    }
}

/// Convert raw liblouis arrays into a [`TranslateOut`], dropping invalid mappings per ADR 5.2.
fn convert_raw(
    raw: &RawResult,
    encoded: &Encoded,
    src_len: u32,
    char_size: u32,
    had_cursor: bool,
) -> Result<TranslateOut, TranslateError> {
    let out_len = raw.words.len().min(raw.out_len);
    let words = &raw.words[..out_len];
    let mut cells = Vec::with_capacity(words.len());
    let mut dots_overflow = 0_u32;
    for (index, &word) in words.iter().enumerate() {
        let idx = u32::try_from(index).unwrap_or(u32::MAX);
        let Some((cell, overflow)) = Cell::from_lou_dots(word) else {
            return Err(TranslateError::BadOutput { index: idx, word });
        };
        if overflow {
            dots_overflow = dots_overflow.saturating_add(1);
        }
        cells.push(cell);
    }
    let out_len_i = c_int::try_from(out_len).unwrap_or(c_int::MAX);
    let mut mapping_valid = true;
    let mut src_cell = Vec::with_capacity(encoded.scalar_count);
    for si in 0..encoded.scalar_count {
        let start = usize::try_from(encoded.scalar_to_unit[si]).unwrap_or(0);
        let end = if char_size == 2 {
            encoded
                .scalar_to_unit
                .get(si + 1)
                .map_or(encoded.units.len(), |u| usize::try_from(*u).unwrap_or(0))
        } else {
            start + 1
        };
        if end > raw.output_pos.len() || start >= end {
            mapping_valid = false;
            break;
        }
        let first = raw.output_pos[start];
        if char_size == 2 {
            for unit_pos in &raw.output_pos[start + 1..end] {
                if *unit_pos != first {
                    mapping_valid = false;
                    break;
                }
            }
        }
        if !mapping_valid || first < 0 || first > out_len_i {
            mapping_valid = false;
            break;
        }
        src_cell.push(u32::try_from(first).unwrap_or(u32::MAX));
    }
    let mut cell_src = Vec::with_capacity(out_len);
    if mapping_valid {
        for &p in raw.input_pos.iter().take(out_len) {
            if p < 0 {
                mapping_valid = false;
                break;
            }
            let scalar = if char_size == 2 {
                let unit_len = c_int::try_from(encoded.units.len()).unwrap_or(c_int::MAX);
                match p.cmp(&unit_len) {
                    std::cmp::Ordering::Greater => {
                        mapping_valid = false;
                        break;
                    }
                    std::cmp::Ordering::Equal => Some(src_len),
                    std::cmp::Ordering::Less => {
                        let idx = usize::try_from(p).unwrap_or(usize::MAX);
                        if encoded.unit_continuation.get(idx).copied().unwrap_or(true) {
                            // Surrogate split: the position points at a low surrogate.
                            mapping_valid = false;
                            break;
                        }
                        encoded.unit_to_scalar.get(idx).copied()
                    }
                }
            } else if p > c_int::try_from(src_len).unwrap_or(c_int::MAX) {
                mapping_valid = false;
                break;
            } else {
                Some(u32::try_from(p).unwrap_or(u32::MAX))
            };
            if let Some(s) = scalar {
                cell_src.push(s);
            } else {
                mapping_valid = false;
                break;
            }
        }
    }
    let cursor = if had_cursor && raw.cursor_out >= 0 {
        let cu = raw.cursor_out;
        if cu <= out_len_i {
            Some(u32::try_from(cu).unwrap_or(0))
        } else {
            None
        }
    } else {
        None
    };
    if mapping_valid {
        Ok(TranslateOut {
            cells,
            cell_src,
            src_cell,
            src_len,
            cursor,
            dots_overflow,
        })
    } else {
        Ok(TranslateOut {
            cells,
            cell_src: Vec::new(),
            src_cell: Vec::new(),
            src_len,
            cursor,
            dots_overflow,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn encode_input_utf32_and_utf16() {
        let e4 = encode_input("a\u{1F600}b", 4);
        assert_eq!(e4.units, vec![u32::from('a'), 0x1F600, u32::from('b')]);
        assert_eq!(e4.scalar_count, 3);
        assert_eq!(e4.scalar_to_unit, vec![0, 1, 2]);
        assert_eq!(e4.unit_to_scalar, vec![0, 1, 2]);
        assert_eq!(e4.unit_continuation, vec![false, false, false]);

        let e2 = encode_input("a\u{1F600}b", 2);
        assert_eq!(e2.scalar_count, 3);
        assert_eq!(e2.units.len(), 4);
        assert_eq!(e2.scalar_to_unit, vec![0, 1, 3]);
        assert_eq!(e2.unit_to_scalar, vec![0, 1, 1, 2]);
        assert_eq!(e2.unit_continuation, vec![false, false, true, false]);
    }

    #[test]
    fn convert_raw_drops_surrogate_split_and_out_of_range() {
        let enc = encode_input("a\u{1F600}b", 2);
        let raw = RawResult {
            words: vec![0x8001, 0x8003],
            output_pos: vec![0, 1, 1, 2],
            input_pos: vec![0, 2], // 2 is the low-surrogate unit
            cursor_out: 0,
            out_len: 2,
        };
        let out = convert_raw(&raw, &enc, 3, 2, false).unwrap();
        assert_eq!(out.cells, vec![Cell(0x01), Cell(0x03)]);
        assert!(out.cell_src.is_empty());
        assert!(out.src_cell.is_empty());

        let enc4 = encode_input("ab", 4);
        let raw = RawResult {
            words: vec![0x8001, 0x8003],
            output_pos: vec![0, 1],
            input_pos: vec![0, 1],
            cursor_out: 1,
            out_len: 2,
        };
        let out = convert_raw(&raw, &enc4, 2, 4, true).unwrap();
        assert_eq!(out.cell_src, vec![0, 1]);
        assert_eq!(out.src_cell, vec![0, 1]);
        assert_eq!(out.cursor, Some(1));

        // Non-dots output word is an error.
        let raw = RawResult {
            words: vec![0x0001],
            output_pos: vec![0],
            input_pos: vec![0],
            cursor_out: 0,
            out_len: 1,
        };
        assert!(matches!(
            convert_raw(&raw, &encode_input("a", 4), 1, 4, false),
            Err(TranslateError::BadOutput { index: 0, .. })
        ));
    }

    #[test]
    fn overflow_bits_are_truncated_and_counted() {
        let enc = encode_input("п", 4);
        let raw = RawResult {
            words: vec![0x8000 | 0x010F],
            output_pos: vec![0],
            input_pos: vec![0],
            cursor_out: 0,
            out_len: 1,
        };
        let out = convert_raw(&raw, &enc, 1, 4, false).unwrap();
        assert_eq!(out.cells, vec![Cell(0x0F)]);
        assert_eq!(out.dots_overflow, 1);
    }
}
