// SPDX-License-Identifier: GPL-3.0-or-later
//! Text-free Layout and symbol-preserving Code view tokenizers (ADR-0037 §3.2).
//!
//! Layout tokens are derived exclusively from `NodeFeatures`-shaped fields (role, selected
//! flags, depth/children buckets, coarse bounds shape/size buckets). Names, descriptions, text
//! lengths, hashes, app class, raw coordinates and pixels are never inputs. A Layout view is a
//! content view, not output `Channel::Layout` (`u_layout` stays 0).

use unicode_normalization::UnicodeNormalization;

/// View-mask bit constants mirrored without a crate dependency on `gorca-content`.
pub const VIEW_MASK_TEXT: u8 = 1 << 0;
/// Structure view bit.
pub const VIEW_MASK_STRUCT: u8 = 1 << 1;
/// Layout view bit.
pub const VIEW_MASK_LAYOUT: u8 = 1 << 2;
/// Code view bit.
pub const VIEW_MASK_CODE: u8 = 1 << 3;
/// Reserved OCR view bit (never produced in 0.7).
pub const VIEW_MASK_OCR: u8 = 1 << 4;

/// Text-free layout features (the `NodeFeatures` subset allowed into the Layout view).
#[derive(Copy, Clone, Debug, Default, Eq, PartialEq)]
pub struct LayoutFeatures {
    /// Role code (`u16`).
    pub role: u16,
    /// Packed `NodeFeatures::flags`.
    pub flags: u16,
    /// Depth in the graph.
    pub depth: u8,
    /// Child count (`NodeFeatures::child_count`).
    pub children: u16,
    /// Surface-relative `[x, y, w, h]`, only shape/size buckets are encoded; `x,y` ignored.
    pub bounds: Option<[i16; 4]>,
}

fn selected_flags(flags: u16) -> u8 {
    const BITS: [(u16, u8); 6] = [(7, 0), (8, 1), (9, 2), (11, 3), (12, 4), (14, 5)];
    let mut out = 0u8;
    let mut i = 0;
    while i < BITS.len() {
        let (src, dst) = BITS[i];
        if flags & (1 << src) != 0 {
            out |= 1 << dst;
        }
        i += 1;
    }
    out
}

fn depth_bucket(depth: u8) -> &'static str {
    match depth {
        0 => "0",
        1 => "1",
        2 => "2",
        3 => "3",
        _ => "4+",
    }
}

fn children_bucket(children: u16) -> &'static str {
    match children {
        0 => "0",
        1 => "1",
        2..=3 => "2-3",
        4..=7 => "4-7",
        _ => "8+",
    }
}

fn size_bucket(max_dim: i32) -> &'static str {
    match max_dim {
        i32::MIN..=0 => "0",
        1..=8 => "1..=8",
        9..=32 => "9..=32",
        33..=128 => "33..=128",
        _ => ">128",
    }
}

fn bounds_tokens(bounds: Option<[i16; 4]>) -> (&'static str, &'static str) {
    let Some([_x, _y, w, h]) = bounds else {
        return ("absent", "0");
    };
    let wi = i32::from(w);
    let hi = i32::from(h);
    let class = if wi <= 0 || hi <= 0 {
        "degenerate"
    } else if 4 * wi >= 3 * hi && 3 * wi <= 4 * hi {
        "square"
    } else if 3 * wi > 4 * hi {
        "wide"
    } else {
        "tall"
    };
    (class, size_bucket(wi.max(hi)))
}

/// Exact lowercase Layout token string:
/// `role:<u16> depth:<0|1|2|3|4+> children:<bucket> flags:<0..63>
/// bounds:<absent|degenerate|square|wide|tall> size:<0|1..=8|9..=32|33..=128|>128>`.
#[must_use]
pub fn layout_tokens(f: &LayoutFeatures) -> String {
    let (bounds_class, size) = bounds_tokens(f.bounds);
    format!(
        "role:{} depth:{} children:{} flags:{} bounds:{bounds_class} size:{size}",
        f.role,
        depth_bucket(f.depth),
        children_bucket(f.children),
        selected_flags(f.flags)
    )
}

fn lower_scalars(s: &str) -> Vec<char> {
    s.nfc().flat_map(char::to_lowercase).collect()
}

fn flush_word(word: &mut Vec<char>, tokens: &mut Vec<String>) {
    if !word.is_empty() {
        let mut t = String::with_capacity(2 + word.len());
        t.push_str("u:");
        t.extend(word.iter());
        tokens.push(t);
        word.clear();
    }
}

fn flush_sym(sym: &mut Vec<char>, tokens: &mut Vec<String>) {
    if !sym.is_empty() {
        let mut t = String::with_capacity(2 + sym.len());
        t.push_str("s:");
        t.extend(sym.iter());
        tokens.push(t);
        sym.clear();
    }
}

/// Symbol-preserving Code tokenizer: lowercase Unicode alphanumeric word runs (`u:<word>`)
/// plus each maximal run of non-whitespace, non-alphanumeric symbols (`s:<run>`), capped at 8
/// scalars per run with deterministic left-to-right splitting.
#[must_use]
pub fn code_tokens(input: &str) -> Vec<String> {
    let mut tokens: Vec<String> = Vec::new();
    let mut word: Vec<char> = Vec::new();
    let mut sym: Vec<char> = Vec::new();
    for c in lower_scalars(input) {
        if c.is_alphanumeric() {
            flush_sym(&mut sym, &mut tokens);
            word.push(c);
        } else if c.is_whitespace() {
            flush_word(&mut word, &mut tokens);
            flush_sym(&mut sym, &mut tokens);
        } else {
            flush_word(&mut word, &mut tokens);
            sym.push(c);
            if sym.len() == 8 {
                flush_sym(&mut sym, &mut tokens);
            }
        }
    }
    flush_word(&mut word, &mut tokens);
    flush_sym(&mut sym, &mut tokens);
    tokens
}
