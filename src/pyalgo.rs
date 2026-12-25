//! Python library algorithms the note migration relies on, reproduced exactly:
//! rapidfuzz `fuzz.ratio` / `fuzz.partial_ratio`, difflib
//! `SequenceMatcher(None, a, b, autojunk=False).get_matching_blocks()`,
//! `statistics.median`, and `str` predicates.

use crate::{py_strtables, py_unicode};
use std::collections::HashMap;

// ------------------------------------------------------------------ str helpers

fn in_table(table: &[(u32, u32)], c: char) -> bool {
    let c = c as u32;
    table.binary_search_by(|&(lo, hi)| if hi < c { std::cmp::Ordering::Less } else if lo > c { std::cmp::Ordering::Greater } else { std::cmp::Ordering::Equal }).is_ok()
}

/// `str.isdigit()` (non-empty, every char a digit).
pub fn isdigit(s: &str) -> bool { !s.is_empty() && s.chars().all(|c| in_table(py_strtables::STR_ISDIGIT, c)) }
/// `c.isalnum()` for one char.
pub fn isalnum(c: char) -> bool { in_table(py_strtables::STR_ISALNUM, c) }
/// `str.strip()`.
pub fn strip(s: &str) -> &str { py_unicode::strip(s) }
/// `"".join(s.split())`.
pub fn no_ws(s: &str) -> String { s.chars().filter(|c| !py_unicode::is_space(*c)).collect() }
/// `len(s)` in code points.
pub fn plen(s: &str) -> usize { s.chars().count() }
/// `any('一' <= c <= '鿿' for c in s)`.
pub fn has_cjk(s: &str) -> bool { s.chars().any(|c| ('\u{4e00}'..='\u{9fff}').contains(&c)) }

/// `unicodedata.normalize('NFKC', c).lower()[0]` (None when empty).
pub fn nfkc_lower_first(c: char) -> Option<char> {
    let cp = c as u32;
    match py_strtables::NFKC_LOWER_FIRST.binary_search_by(|&(k, _)| k.cmp(&cp)) {
        Ok(i) => { let v = py_strtables::NFKC_LOWER_FIRST[i].1; if v == 0 { None } else { char::from_u32(v) } }
        Err(_) => Some(c),
    }
}

/// `re.findall(r"(?<!\d)\d{3}(?!\d)", s)`: digit runs of exactly three.
pub fn codes3(s: &str) -> Vec<String> {
    let chars: Vec<char> = s.chars().collect();
    let mut out = Vec::new();
    let mut i = 0;
    while i < chars.len() {
        if py_unicode::is_digit(chars[i]) {
            let start = i;
            while i < chars.len() && py_unicode::is_digit(chars[i]) { i += 1; }
            if i - start == 3 { out.push(chars[start..i].iter().collect()); }
        } else { i += 1; }
    }
    out
}

/// `statistics.median`.
pub fn median(mut v: Vec<f64>) -> f64 {
    v.sort_by(|a, b| a.partial_cmp(b).unwrap());
    let n = v.len();
    if n % 2 == 1 { v[n / 2] } else { (v[n / 2 - 1] + v[n / 2]) / 2.0 }
}

// ------------------------------------------------------------------ rapidfuzz

/// Bit-parallel LCS (Hyyrö) of `pattern` against `text`, with precomputed masks.
struct Pattern { words: usize, masks: HashMap<char, Vec<u64>> }

impl Pattern {
    fn new(p: &[char]) -> Self {
        let words = p.len().div_ceil(64).max(1);
        let mut masks: HashMap<char, Vec<u64>> = HashMap::new();
        for (i, c) in p.iter().enumerate() {
            masks.entry(*c).or_insert_with(|| vec![0; words])[i / 64] |= 1u64 << (i % 64);
        }
        Pattern { words, masks }
    }
    fn lcs(&self, text: &[char]) -> usize {
        let mut s = vec![u64::MAX; self.words];
        for c in text {
            let Some(m) = self.masks.get(c) else { continue };
            let mut carry = 0u64;
            for w in 0..self.words {
                let u = s[w] & m[w];
                let (x1, c1) = s[w].overflowing_add(u);
                let (x, c2) = x1.overflowing_add(carry);
                carry = (c1 || c2) as u64;
                s[w] = x | (s[w] - u);
            }
        }
        s.iter().map(|w| (!w).count_ones() as usize).sum()
    }
}

fn norm_sim(len1: usize, len2: usize, lcs: usize) -> f64 {
    let maximum = len1 + len2;
    if maximum == 0 { return 1.0; }
    let dist = maximum - 2 * lcs;
    1.0 - dist as f64 / maximum as f64
}

/// `fuzz.ratio`.
pub fn ratio_chars(a: &[char], b: &[char]) -> f64 {
    let lcs = if a.is_empty() || b.is_empty() { 0 } else { Pattern::new(a).lcs(b) };
    norm_sim(a.len(), b.len(), lcs) * 100.0
}

/// `fuzz.ratio`.
pub fn ratio(a: &str, b: &str) -> f64 {
    let (a, b): (Vec<char>, Vec<char>) = (a.chars().collect(), b.chars().collect());
    ratio_chars(&a, &b)
}

/// rapidfuzz `_partial_ratio_impl` (len(s1) <= len(s2)); score in 0..=1 unless 100.
fn partial_impl(s1: &[char], s2: &[char]) -> f64 {
    let (len1, len2) = (s1.len(), s2.len());
    let set: std::collections::HashSet<char> = s1.iter().copied().collect();
    let pat = Pattern::new(s1);
    let sim = |sub: &[char]| norm_sim(len1, sub.len(), pat.lcs(sub));
    let mut best = 0.0f64;
    for i in 1..len1 {
        if !set.contains(&s2[i - 1]) { continue; }
        let r = sim(&s2[..i]);
        if r > best { best = r; if best == 1.0 { return 100.0; } }
    }
    for i in 0..len2 - len1 {
        if !set.contains(&s2[i + len1 - 1]) { continue; }
        let r = sim(&s2[i..i + len1]);
        if r > best { best = r; if best == 1.0 { return 100.0; } }
    }
    for i in len2 - len1..len2 {
        if !set.contains(&s2[i]) { continue; }
        let r = sim(&s2[i..]);
        if r > best { best = r; if best == 1.0 { return 100.0; } }
    }
    best * 100.0
}

/// `fuzz.partial_ratio`.
pub fn partial_ratio_chars(s1: &[char], s2: &[char]) -> f64 {
    if s1.is_empty() && s2.is_empty() { return 100.0; }
    if s1.is_empty() || s2.is_empty() { return 0.0; }
    let (shorter, longer) = if s1.len() <= s2.len() { (s1, s2) } else { (s2, s1) };
    let mut score = partial_impl(shorter, longer);
    if score != 100.0 && s1.len() == s2.len() {
        let other = partial_impl(longer, shorter);
        if other > score { score = other; }
    }
    score
}

/// `fuzz.partial_ratio`.
pub fn partial_ratio(a: &str, b: &str) -> f64 {
    let (a, b): (Vec<char>, Vec<char>) = (a.chars().collect(), b.chars().collect());
    partial_ratio_chars(&a, &b)
}

// ------------------------------------------------------------------ difflib

/// `SequenceMatcher(None, a, b, autojunk=False).get_matching_blocks()`.
pub fn matching_blocks(a: &[char], b: &[char]) -> Vec<(usize, usize, usize)> {
    let mut b2j: HashMap<char, Vec<usize>> = HashMap::new();
    for (j, c) in b.iter().enumerate() { b2j.entry(*c).or_default().push(j); }
    let mut j2len = vec![0usize; b.len() + 1];
    let mut newj2len = vec![0usize; b.len() + 1];
    let mut touched: Vec<usize> = Vec::new();
    let mut newtouched: Vec<usize> = Vec::new();
    let mut longest = |alo: usize, ahi: usize, blo: usize, bhi: usize| -> (usize, usize, usize) {
        let (mut besti, mut bestj, mut bestsize) = (alo, blo, 0usize);
        for &t in &touched { j2len[t] = 0; }
        touched.clear();
        for i in alo..ahi {
            newtouched.clear();
            if let Some(js) = b2j.get(&a[i]) {
                for &j in js {
                    if j < blo { continue; }
                    if j >= bhi { break; }
                    // j2len is indexed by j + 1 so that j - 1 (= j2len[j]) needs no sign.
                    let k = j2len[j] + 1;
                    newj2len[j + 1] = k;
                    newtouched.push(j + 1);
                    if k > bestsize { besti = i + 1 - k; bestj = j + 1 - k; bestsize = k; }
                }
            }
            for &t in &touched { j2len[t] = 0; }
            for &t in &newtouched { j2len[t] = newj2len[t]; newj2len[t] = 0; }
            std::mem::swap(&mut touched, &mut newtouched);
        }
        while besti > alo && bestj > blo && a[besti - 1] == b[bestj - 1] { besti -= 1; bestj -= 1; bestsize += 1; }
        while besti + bestsize < ahi && bestj + bestsize < bhi && a[besti + bestsize] == b[bestj + bestsize] { bestsize += 1; }
        (besti, bestj, bestsize)
    };
    let mut queue = vec![(0, a.len(), 0, b.len())];
    let mut blocks = Vec::new();
    while let Some((alo, ahi, blo, bhi)) = queue.pop() {
        let (i, j, k) = longest(alo, ahi, blo, bhi);
        if k > 0 {
            blocks.push((i, j, k));
            if alo < i && blo < j { queue.push((alo, i, blo, j)); }
            if i + k < ahi && j + k < bhi { queue.push((i + k, ahi, j + k, bhi)); }
        }
    }
    blocks.sort();
    let (mut i1, mut j1, mut k1) = (0, 0, 0);
    let mut out = Vec::new();
    for (i2, j2, k2) in blocks {
        if i1 + k1 == i2 && j1 + k1 == j2 { k1 += k2; } else {
            if k1 > 0 { out.push((i1, j1, k1)); }
            (i1, j1, k1) = (i2, j2, k2);
        }
    }
    if k1 > 0 { out.push((i1, j1, k1)); }
    out.push((a.len(), b.len(), 0));
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn rapidfuzz_values() {
        assert_eq!(partial_ratio("this is a test", "this is a test!"), 100.0);
        assert!((partial_ratio("a certain string", "cetain") - 83.33333333333334).abs() < 1e-12);
        assert_eq!(partial_ratio("", ""), 100.0);
        assert_eq!(partial_ratio("abc", ""), 0.0);
        assert!((ratio("this is a test", "this is a test!") - 96.55172413793103).abs() < 1e-12);
    }

    #[test]
    fn difflib_blocks() {
        let a: Vec<char> = "abxcd".chars().collect();
        let b: Vec<char> = "abcd".chars().collect();
        assert_eq!(matching_blocks(&a, &b), vec![(0, 0, 2), (3, 2, 2), (5, 4, 0)]);
    }

    #[test]
    fn str_helpers() {
        assert_eq!(codes3("a123b4567 890"), vec!["123", "890"]);
        assert!(isdigit("²3"));
        assert_eq!(nfkc_lower_first('Ａ'), Some('a'));
        assert_eq!(median(vec![3.0, 1.0, 2.0, 10.0]), 2.5);
    }
}
