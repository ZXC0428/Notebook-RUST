//! Text alignment with the results of rapidfuzz's `Levenshtein.opcodes`,
//! `Levenshtein.distance` and `fuzz.ratio`.
//!
//! Several alignments can be equally short, and the difference report depends
//! on which one is chosen, so the choices (including the Hirschberg split for
//! long texts) follow rapidfuzz. In a few long texts with many edits another
//! equally short alignment is chosen, because rapidfuzz computes a narrower
//! band there.
//!
//! Every function works on one 64-row block of the first text at a time and
//! carries the horizontal differences over to the next block.

use std::collections::HashMap;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Tag { Equal, Replace, Insert, Delete }

/// `text1[i..i2]` becomes `text2[j..j2]`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Opcode { pub tag: Tag, pub i: usize, pub i2: usize, pub j: usize, pub j2: usize }

#[derive(Clone, Copy, PartialEq)]
enum Kind { Replace, Insert, Delete }
/// One single-character edit at a position of both texts.
struct Edit { kind: Kind, src: usize, dest: usize }

/// Characters replaced by small consecutive numbers, usable as table indexes.
pub struct Encoder { ids: HashMap<char, u32> }

impl Encoder {
    pub fn new() -> Self { Encoder { ids: HashMap::new() } }
    pub fn encode(&mut self, text: &[char]) -> Vec<u32> {
        text.iter().map(|c| { let next = self.ids.len() as u32; *self.ids.entry(*c).or_insert(next) }).collect()
    }
    pub fn len(&self) -> usize { self.ids.len() }
}

fn affix(a: &[u32], b: &[u32]) -> (usize, usize) {
    let prefix = a.iter().zip(b).take_while(|(x, y)| x == y).count();
    let suffix = a[prefix..].iter().rev().zip(b[prefix..].iter().rev()).take_while(|(x, y)| x == y).count();
    (prefix, suffix)
}

/// Vertical differences of the last column, and optionally of a band around
/// the diagonal for walking the alignment back.
struct Matrix { distance: usize, last: Vec<(u64, u64)>, first: Vec<usize>, band: Vec<Vec<(u64, u64)>> }

fn matrix(a: &[u32], b: &[u32], table: &mut [u64], keep: Option<usize>) -> Matrix {
    let mut result = Matrix { distance: a.len(), last: Vec::new(), first: Vec::new(), band: Vec::new() };
    let mut carry = vec![(1u64, 0u64); b.len()];
    if a.is_empty() { result.distance = b.len(); return result; }
    for (number, block) in a.chunks(64).enumerate() {
        for (bit, id) in block.iter().enumerate() { table[*id as usize] |= 1 << bit; }
        let top = block.len() - 1;
        let (from, to) = match keep {
            Some(width) => ((number * 64).saturating_sub(width + 1), ((number + 1) * 64 + width + 1).min(b.len())),
            None => (0, 0),
        };
        let mut row = Vec::with_capacity(to.saturating_sub(from));
        let (mut vp, mut vn) = (!0u64, 0u64);
        for (j, id) in b.iter().enumerate() {
            let (hp_in, hn_in) = carry[j];
            let x = table[*id as usize] | hn_in;
            let d0 = ((x & vp).wrapping_add(vp) ^ vp) | x | vn;
            let hp = vn | !(d0 | vp);
            let hn = d0 & vp;
            carry[j] = ((hp >> top) & 1, (hn >> top) & 1);
            let hp = (hp << 1) | hp_in;
            let hn = (hn << 1) | hn_in;
            vp = hn | !(d0 | hp);
            vn = hp & d0;
            if j >= from && j < to { row.push((vp, vn)); }
        }
        for id in block { table[*id as usize] = 0; }
        result.last.push((vp, vn));
        if keep.is_some() { result.first.push(from); result.band.push(row); }
    }
    result.distance = (a.len() as i64 + carry.iter().map(|(p, n)| *p as i64 - *n as i64).sum::<i64>()) as usize;
    result
}

fn distance_ids(a: &[u32], b: &[u32], table: &mut [u64]) -> usize {
    let (prefix, suffix) = affix(a, b);
    matrix(&a[prefix..a.len() - suffix], &b[prefix..b.len() - suffix], table, None).distance
}

pub fn distance(a: &[char], b: &[char]) -> usize {
    let mut encoder = Encoder::new();
    let (a, b) = (encoder.encode(a), encoder.encode(b));
    // The shorter text in the bit rows needs fewer blocks; the result is the same.
    let (a, b) = if a.len() <= b.len() { (a, b) } else { (b, a) };
    distance_ids(&a, &b, &mut vec![0; encoder.len()])
}

/// Distance of every prefix of `a` to the whole of `b`.
fn prefix_scores(a: &[u32], b: &[u32], table: &mut [u64]) -> Vec<usize> {
    let last = matrix(a, b, table, None).last;
    let mut score = b.len();
    let mut scores = Vec::with_capacity(a.len() + 1);
    scores.push(score);
    for i in 0..a.len() {
        let (vp, vn) = last[i / 64];
        score = score + ((vp >> (i % 64)) & 1) as usize - ((vn >> (i % 64)) & 1) as usize;
        scores.push(score);
    }
    scores
}

fn align(a: &[u32], b: &[u32], table: &mut [u64], limit: usize, src: usize, dest: usize, edits: &mut Vec<Edit>) {
    let (prefix, suffix) = affix(a, b);
    let (a, b) = (&a[prefix..a.len() - suffix], &b[prefix..b.len() - suffix]);
    let (src, dest) = (src + prefix, dest + prefix);
    let limit = limit.min(a.len().max(b.len()));
    let band = a.len().min(2 * limit + 1);
    if 2 * band * b.len() / 8 < 1024 * 1024 || a.len() < 65 || b.len() < 10 {
        let m = matrix(a, b, table, Some(limit));
        let get = |row: usize, col: usize| {
            let block = col / 64;
            let (vp, vn) = row.checked_sub(m.first[block]).and_then(|r| m.band[block].get(r)).copied().unwrap_or((!0, 0));
            ((vp >> (col % 64)) & 1 == 1, (vn >> (col % 64)) & 1 == 1)
        };
        let start = edits.len();
        let (mut col, mut row) = (a.len(), b.len());
        while row > 0 && col > 0 {
            if get(row - 1, col - 1).0 {
                col -= 1;
                edits.push(Edit { kind: Kind::Delete, src: src + col, dest: dest + row });
            } else {
                row -= 1;
                if row > 0 && get(row - 1, col - 1).1 {
                    edits.push(Edit { kind: Kind::Insert, src: src + col, dest: dest + row });
                } else {
                    col -= 1;
                    if a[col] != b[row] { edits.push(Edit { kind: Kind::Replace, src: src + col, dest: dest + row }); }
                }
            }
        }
        while col > 0 { col -= 1; edits.push(Edit { kind: Kind::Delete, src: src + col, dest: dest + row }); }
        while row > 0 { row -= 1; edits.push(Edit { kind: Kind::Insert, src: src + col, dest: dest + row }); }
        edits[start..].reverse();
        return;
    }
    // Hirschberg: split where both halves together are shortest.
    let middle = b.len() / 2;
    let left = prefix_scores(a, &b[..middle], table);
    let backwards = |text: &[u32]| text.iter().rev().copied().collect::<Vec<_>>();
    let right = prefix_scores(&backwards(a), &backwards(&b[middle..]), table);
    let split = (0..=a.len()).min_by_key(|&i| left[i] + right[a.len() - i]).unwrap_or(0);
    align(&a[..split], &b[..middle], table, left[split], src, dest, edits);
    align(&a[split..], &b[middle..], table, right[a.len() - split], src + split, dest + middle, edits);
}

/// Changed and equal spans that turn `a` into `b`.
pub fn opcodes(a: &[char], b: &[char]) -> Vec<Opcode> {
    let mut encoder = Encoder::new();
    let (x, y) = (encoder.encode(a), encoder.encode(b));
    let mut table = vec![0; encoder.len()];
    let mut limit = x.len().max(y.len());
    if limit > 62 { limit = distance_ids(&x, &y, &mut table); }
    let mut edits = Vec::new();
    align(&x, &y, &mut table, limit, 0, 0, &mut edits);

    let mut result = Vec::new();
    let (mut i, mut j, mut n) = (0, 0, 0);
    while n < edits.len() {
        if i < edits[n].src || j < edits[n].dest {
            result.push(Opcode { tag: Tag::Equal, i, i2: edits[n].src, j, j2: edits[n].dest });
            (i, j) = (edits[n].src, edits[n].dest);
        }
        let (kind, i0, j0) = (edits[n].kind, i, j);
        while n < edits.len() && edits[n].kind == kind && edits[n].src == i && edits[n].dest == j {
            if kind != Kind::Insert { i += 1; }
            if kind != Kind::Delete { j += 1; }
            n += 1;
        }
        let tag = match kind { Kind::Replace => Tag::Replace, Kind::Insert => Tag::Insert, Kind::Delete => Tag::Delete };
        result.push(Opcode { tag, i: i0, i2: i, j: j0, j2: j });
    }
    if i < a.len() || j < b.len() { result.push(Opcode { tag: Tag::Equal, i, i2: a.len(), j, j2: b.len() }); }
    result
}

/// `fuzz.ratio / 100` of two encoded texts: 1 for equal, 0 for nothing shared.
pub fn ratio_ids(a: &[u32], b: &[u32], table: &mut [u64]) -> f64 {
    let total = a.len() + b.len();
    if total == 0 { return 1.0; }
    let (prefix, suffix) = affix(a, b);
    let (a, b) = (&a[prefix..a.len() - suffix], &b[prefix..b.len() - suffix]);
    let (a, b) = if a.len() <= b.len() { (a, b) } else { (b, a) };
    let mut common = prefix + suffix;
    let mut carry = vec![false; b.len()];
    for block in a.chunks(64) {
        for (bit, id) in block.iter().enumerate() { table[*id as usize] |= 1 << bit; }
        let mut s = !0u64;
        for (id, c) in b.iter().zip(carry.iter_mut()) {
            let u = s & table[*id as usize];
            let (sum, first) = s.overflowing_add(u);
            let (sum, second) = sum.overflowing_add(*c as u64);
            *c = first || second;
            s = sum | (s - u);
        }
        for id in block { table[*id as usize] = 0; }
        common += s.count_zeros() as usize;
    }
    1.0 - (total - 2 * common) as f64 / total as f64
}

/// `fuzz.ratio / 100`.
pub fn ratio(a: &[char], b: &[char]) -> f64 {
    let mut encoder = Encoder::new();
    let (a, b) = (encoder.encode(a), encoder.encode(b));
    ratio_ids(&a, &b, &mut vec![0; encoder.len()])
}

#[cfg(test)]
mod tests {
    use super::*;
    fn chars(text: &str) -> Vec<char> { text.chars().collect() }
    fn spans(a: &str, b: &str) -> Vec<(Tag, usize, usize, usize, usize)> {
        opcodes(&chars(a), &chars(b)).iter().map(|o| (o.tag, o.i, o.i2, o.j, o.j2)).collect()
    }

    #[test]
    fn opcodes_match_rapidfuzz() {
        assert_eq!(spans("qabxcd", "abycdf"), vec![
            (Tag::Delete, 0, 1, 0, 0), (Tag::Equal, 1, 3, 0, 2), (Tag::Replace, 3, 4, 2, 3),
            (Tag::Equal, 4, 6, 3, 5), (Tag::Insert, 6, 6, 5, 6)]);
        assert_eq!(spans("", "ab"), vec![(Tag::Insert, 0, 0, 0, 2)]);
        assert!(spans("", "").is_empty());
    }

    /// Long texts take the Hirschberg path; the result must still be a
    /// shortest edit that rebuilds the second text.
    #[test]
    fn long_texts_are_rebuilt_with_the_shortest_edit() {
        let mut seed = 7u64;
        let mut next = |n: u64| { seed = seed.wrapping_mul(6364136223846793005).wrapping_add(1442695040888963407); (seed >> 33) % n };
        let a: Vec<char> = (0..6000).map(|_| (b'a' + next(6) as u8) as char).collect();
        let b: Vec<char> = a.iter().flat_map(|c| match next(4) { 0 => vec![], 1 => vec![*c, 'z'], _ => vec![*c] }).collect();
        let ops = opcodes(&a, &b);
        let (mut rebuilt, mut cost) = (Vec::new(), 0);
        for o in &ops {
            if o.tag == Tag::Equal { rebuilt.extend_from_slice(&a[o.i..o.i2]); }
            else { rebuilt.extend_from_slice(&b[o.j..o.j2]); cost += (o.i2 - o.i).max(o.j2 - o.j); }
        }
        assert_eq!(rebuilt, b);
        assert_eq!(cost, distance(&a, &b));
    }

    #[test]
    fn ratio_matches_rapidfuzz() {
        assert_eq!(ratio(&chars("abcdefghij"), &chars("abcdefgxyz")), 1.0 - 6.0 / 20.0);
        assert_eq!(ratio(&[], &[]), 1.0);
        assert_eq!(ratio(&chars("ab"), &[]), 0.0);
    }
}
