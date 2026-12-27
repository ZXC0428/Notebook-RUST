//! Comparable PDF text with character positions retained for highlighting.

use super::{around, cell, Char};
use crate::{py_unicode::{is_digit, is_space}, pymu::PyDoc};
use std::collections::HashMap;
use unicode_normalization::UnicodeNormalization;

/// Symbol fonts store pictures at ordinary character codes, and exports
/// disagree on both the font name (Wingdings, Wingdings-Regular) and whether
/// the code is raw or moved to the private-use area (U+F0xx). Glyphs are
/// therefore looked up by font family and code, and only inside a symbol font:
/// a real pound sign in a text font must stay a pound sign. `None` is a space.
/// Glyphs not listed are kept as they are, so an unknown symbol is not hidden.
fn symbol_glyph(family: &str, code: u32) -> Option<Option<char>> {
    Some(match (family, code) {
        ("wingdings" | "wingdings2" | "symbol", 0x20) => None,
        ("wingdings", 0x6C | 0x9E | 0x9F) => Some('•'),
        ("wingdings", 0x6E | 0xA7) => Some('■'),
        ("wingdings", 0x75) => Some('◆'),
        ("wingdings", 0x76) => Some('❖'),
        ("wingdings", 0xD8) => Some('➢'),
        ("wingdings", 0xE0) => Some('→'),
        ("wingdings", 0xE8) => Some('➔'),
        ("wingdings", 0xFE) => Some('þ'),
        ("wingdings2", 0xA3) => Some('£'),
        ("symbol", 0x28) => Some('('),
        ("symbol", 0x29) => Some(')'),
        ("symbol", 0xA3) => Some('≤'),
        ("symbol", 0xB3) => Some('≥'),
        ("symbol", 0xB7) => Some('•'),
        _ => return None,
    })
}

/// The symbol font family, regardless of how the export spells it.
fn symbol_family(font: &str) -> Option<&'static str> {
    let name: String = font.rsplit('+').next()?.to_lowercase().chars()
        .filter(|c| c.is_ascii_lowercase() || c.is_ascii_digit()).collect();
    let (family, mut rest) = ["wingdings2", "wingdings3", "wingdings", "symbol"].into_iter()
        .find_map(|family| Some((family, name.strip_prefix(family)?)))?;
    while !rest.is_empty() {
        rest = ["mt", "ps", "regular", "normal", "bold", "italic"].iter().find_map(|style| rest.strip_prefix(style))?;
    }
    Some(family)
}

/// Map a symbol-font character to one shared character (`None` for a space).
fn normalize_symbol(font: &str, c: char) -> Option<char> {
    let Some(family) = symbol_family(font) else { return Some(c) };
    let mut code = c as u32;
    if (0xF000..=0xF0FF).contains(&code) {
        code -= 0xF000;
    } else if family == "symbol" || code > 0xFF {
        // Text already decoded from Symbol is ordinary text (Greek, brackets).
        // A decoded bullet can be a circle of a different size.
        return Some(if c == '⚫' { '•' } else { c });
    }
    symbol_glyph(family, code).unwrap_or(Some(c))
}

fn is_page_number(text: &[char]) -> bool {
    !text.is_empty() && (text.iter().all(|c| is_digit(*c)) || text.iter().all(|c| "ivxlcdmIVXLCDM".contains(*c)))
}

/// Characters of a page in reading order, without page numbers in the margin
/// and without glyphs that are drawn twice at the same place.
///
/// Sorting single glyphs by height would interleave neighbouring table cells
/// and superscripts, so the order of the PDF is kept.
pub fn page_characters(doc: &PyDoc, page: usize) -> Vec<Char> {
    let lines = doc.raw_lines(page);
    let height = doc.rect(page).height();
    let rows: Vec<(f64, f64)> = lines.iter().filter(|line| line.chars.iter().any(|c| !is_space(c.c)))
        .map(|line| (line.bbox.y0, line.bbox.y1)).collect();
    let mut result: Vec<Char> = Vec::new();
    let mut seen: HashMap<(char, i64, i64), Vec<(f64, f64)>> = HashMap::new();
    for line in &lines {
        let (y0, y1) = (line.bbox.y0, line.bbox.y1);
        if y1 < height * 0.08 || y0 > height * 0.9 {
            let text: String = line.chars.iter().map(|c| c.c).collect();
            let text: Vec<char> = text.trim_matches(is_space).chars().collect();
            // A page number stands alone. A number with text beside it can be
            // a code in the first or last row of a table.
            if is_page_number(&text) && rows.iter().filter(|(top, bottom)| *top < y1 - 1.0 && *bottom > y0 + 1.0).count() == 1 {
                continue;
            }
        }
        for item in &line.chars {
            let (font, r) = (&*item.font, item.bbox);
            // Some exports move the space (0x20) to the private-use area.
            // Other private-use characters may carry meaningful symbols.
            if item.c == '\u{f020}' { continue; }
            for value in item.c.nfkc().filter(|c| !is_space(*c)) {
                let Some(c) = normalize_symbol(font, value) else { continue };
                let (x, y) = (cell(r.x0, 3.0), cell(r.y0, 3.0));
                let duplicate = r.width() > 0.01 && around(x, y).any(|(x, y)| seen.get(&(c, x, y)).is_some_and(|places|
                    places.iter().any(|(px, py)| (r.x0 - px).abs() < 1.5 && (r.y0 - py).abs() < 1.5)));
                if !duplicate {
                    result.push(Char { c, r });
                    seen.entry((c, x, y)).or_default().push((r.x0, r.y0));
                }
            }
        }
    }
    drop_hidden_copies(result)
}

/// ActualText can be emitted as zero-width characters, followed by the same
/// visible text. Only the provably repeated end is removed; the rest can
/// contain a real character.
fn drop_hidden_copies(chars: Vec<Char>) -> Vec<Char> {
    let mut cleaned = Vec::with_capacity(chars.len());
    let mut i = 0;
    while i < chars.len() {
        if chars[i].r.width() > 0.01 { cleaned.push(chars[i]); i += 1; continue; }
        let end = (i..chars.len()).find(|&n| chars[n].r.width() > 0.01).unwrap_or(chars.len());
        let tail = &chars[i..end];
        let following = &chars[end..(end + tail.len()).min(chars.len())];
        let mut overlap = (2..=tail.len().min(following.len())).rev()
            .find(|&n| tail[tail.len() - n..].iter().zip(following).all(|(a, b)| a.c == b.c)).unwrap_or(0);
        // A single zero-width character is a copy only when both are on the
        // same line and within one character height of each other.
        if let (0, Some(hidden), Some(visible)) = (overlap, tail.last(), following.first()) {
            if hidden.c == visible.c && (hidden.r.y0 - visible.r.y0).abs() <= 1.5
                && (hidden.r.x0 - visible.r.x0).abs() <= hidden.r.height().max(visible.r.height()) * 1.5 { overlap = 1; }
        }
        cleaned.extend_from_slice(&tail[..tail.len() - overlap]);
        i = end;
    }
    cleaned
}

const TOLERANCE: f64 = 1.5;

/// Whether both pages have the same characters at the same positions,
/// whatever their order. An empty text layer is not evidence of equality.
pub fn is_visually_identical(left: &[Char], right: &[Char]) -> bool {
    if left.is_empty() || left.len() != right.len() { return false; }
    let mut buckets: HashMap<(char, i64, i64), Vec<usize>> = HashMap::new();
    for (index, c) in right.iter().enumerate() {
        buckets.entry((c.c, cell(c.r.x0, TOLERANCE), cell(c.r.y0, TOLERANCE))).or_default().push(index);
    }
    let mut used = vec![false; right.len()];
    for c in left {
        let mut best: Option<(usize, f64)> = None;
        for (x, y) in around(cell(c.r.x0, TOLERANCE), cell(c.r.y0, TOLERANCE)) {
            for &index in buckets.get(&(c.c, x, y)).into_iter().flatten() {
                let (dx, dy) = ((c.r.x0 - right[index].r.x0).abs(), (c.r.y0 - right[index].r.y0).abs());
                if !used[index] && dx <= TOLERANCE && dy <= TOLERANCE && best.is_none_or(|(_, d)| dx + dy < d) {
                    best = Some((index, dx + dy));
                }
            }
        }
        let Some((index, _)) = best else { return false };
        used[index] = true;
    }
    true
}

/// Finds characters near a position of one page.
pub struct PositionIndex { buckets: HashMap<(char, i64, i64), Vec<(f64, f64)>> }

impl PositionIndex {
    pub fn new(chars: &[Char]) -> Self {
        let mut buckets: HashMap<_, Vec<_>> = HashMap::new();
        for c in chars {
            buckets.entry((c.c, cell(c.r.x0, TOLERANCE), cell(c.r.y0, TOLERANCE))).or_default().push((c.r.x0, c.r.y0));
        }
        PositionIndex { buckets }
    }

    pub fn contains_all(&self, subset: &[Char]) -> bool {
        !subset.is_empty() && subset.iter().all(|c| {
            around(cell(c.r.x0, TOLERANCE), cell(c.r.y0, TOLERANCE)).any(|(x, y)| self.buckets.get(&(c.c, x, y)).is_some_and(|places|
                places.iter().any(|(px, py)| (c.r.x0 - px).abs() <= TOLERANCE && (c.r.y0 - py).abs() <= TOLERANCE)))
        })
    }
}

#[cfg(test)]
mod tests {
    use super::{super::row, *};

    #[test]
    fn symbols_are_shared_between_exports() {
        for font in ["Wingdings", "Wingdings-Regular", "ABCDEF+Wingdings"] {
            assert_eq!(normalize_symbol(font, '\u{f0a7}'), Some('■'));
            assert_eq!(normalize_symbol(font, '§'), Some('■'));
            assert_eq!(normalize_symbol(font, '\u{f020}'), None);
        }
        assert_eq!(normalize_symbol("SymbolMT", '\u{f0b3}'), Some('≥'));
        assert_eq!(normalize_symbol("SymbolMT", '('), Some('('));
        assert_eq!(normalize_symbol("Calibri", '£'), Some('£'));
        assert_eq!(symbol_family("SymbolaRound"), None);
    }

    #[test]
    fn hidden_copies_are_removed_but_real_characters_stay() {
        let mut chars = row("Xab", 0.0, 0.0);
        for c in &mut chars { c.r.x1 = c.r.x0; }
        chars.extend(row("abc", 10.0, 0.0));
        let text: String = drop_hidden_copies(chars).iter().map(|c| c.c).collect();
        assert_eq!(text, "Xabc");
    }

    #[test]
    fn identical_pages_ignore_the_reading_order() {
        let left = row("abcd", 0.0, 0.0);
        let mut right = left.clone();
        right.reverse();
        assert!(is_visually_identical(&left, &right));
        right[0].r.x0 += 5.0;
        assert!(!is_visually_identical(&left, &right));
        assert!(!is_visually_identical(&[], &[]));
    }
}
