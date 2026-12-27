//! Describe every difference between two versions.
//!
//! Text is compared between reliable page anchors, but every character keeps
//! its own page. A change can thus go from old pages 47–48 to new pages 48–49.

use super::{characters, count, find, layout::{self, Segment}, levenshtein::{opcodes, ratio, Opcode, Tag}, parallel,
    text_content::{is_visually_identical, PositionIndex}, Char, Pages, Pairs, Res};
use crate::pymu::{PyDoc, R};
use serde::{Deserialize, Serialize};
use std::{cell::OnceCell, collections::{BTreeSet, HashMap, HashSet}};

/// Reports of an older version are built again.
pub const SCHEMA_VERSION: u32 = 1;

#[derive(Serialize, Deserialize)]
pub struct Report {
    pub schema_version: u32,
    pub old_page_count: usize,
    pub new_page_count: usize,
    /// One-based pages with the same content, for scrolling both PDFs together.
    pub matching_pages: Vec<(i64, i64)>,
    pub changed_pages: Vec<usize>,
    /// Pages whose text order is complex enough to check by eye.
    pub review_pages: Vec<usize>,
    pub changes: Vec<Change>,
}

/// Page numbers are one-based, except in the marks: (zero-based page, x0, y0, x1, y1).
#[derive(Serialize, Deserialize)]
pub struct Change {
    pub kind: String,
    pub old_pages: Vec<usize>,
    pub new_pages: Vec<usize>,
    pub old_text: String,
    pub new_text: String,
    pub old_before: String,
    pub old_after: String,
    pub new_before: String,
    pub new_after: String,
    pub confidence: String,
    pub review: bool,
    pub old_marks: Vec<(usize, f64, f64, f64, f64)>,
    pub new_marks: Vec<(usize, f64, f64, f64, f64)>,
}

/// Bullets that PDF readers may reorder or duplicate between versions without
/// any visible change.
fn is_bullet(c: char) -> bool { "•●○■□◆◇▲△▽▼☆★※►◎\u{3000}".contains(c) }
/// Punctuation is not reported: reviewers care about words and numbers.
/// Comparison and math signs (< > = + ≥ ≤ ± %) are deliberately absent.
fn is_punctuation(c: char) -> bool { "，。、；：？！「」『』（）《》〈〉【】〔〕…‧·・,.;:?!()[]{}\"'“”‘’".contains(c) }
fn is_dash(c: char) -> bool { "-‐‑‒–—―−".contains(c) }

/// Variants of one mark compare as equal where the mark itself matters.
fn same_mark(c: char) -> char {
    match c {
        '、' => ',',
        '‧' | '·' | '・' => '.',
        '“' | '”' => '"',
        '‘' | '’' => '\'',
        c if is_dash(c) => '-',
        c => c,
    }
}

/// Whether `text[index]` is punctuation or a bullet with no value of its own.
///
/// Marks belonging to a number or code stay comparable, so 1.5 / 15,
/// C50.1 / C501 and ER- / ER are still reported.
fn is_ignorable(text: &[char], index: usize) -> bool {
    let c = text[index];
    if is_bullet(c) { return true; }
    let before = index.checked_sub(1).map(|i| text[i]);
    let after = text.get(index + 1).copied();
    if is_dash(c) {
        // Only a word hyphen, a dash between CJK words or a dash rule is
        // decoration. Elsewhere it can be a minus, a range or "negative".
        let plain = |v: char| is_dash(v) || (is_punctuation(v) && v != '(' && v != ')')
            || ('\u{4e00}'..='\u{9fff}').contains(&v) || v.is_ascii_lowercase();
        return before.is_some_and(plain) && after.is_some_and(plain);
    }
    if !is_punctuation(c) { return false; }
    let digit = |v: Option<char>| v.is_some_and(|v| v.is_ascii_digit());
    let code = |v: Option<char>| v.is_some_and(|v| v.is_ascii_alphanumeric());
    if digit(before) && digit(after) { return false; }
    if ".,:".contains(c) {
        if (digit(before) && code(after)) || (digit(after) && code(before)) { return false; }
        // A leading decimal point such as p<.05
        if c == '.' && digit(after) && before.is_some_and(|v| "<>=≤≥".contains(v)) { return false; }
    }
    true
}

/// Text without ignorable marks, and the position of every character left.
struct Comparable { text: Vec<char>, positions: Vec<usize>, length: usize }

impl Comparable {
    fn new(text: &[char]) -> Self {
        let positions: Vec<usize> = (0..text.len()).filter(|&i| !is_ignorable(text, i)).collect();
        Comparable { text: positions.iter().map(|&i| same_mark(text[i])).collect(), positions, length: text.len() }
    }
    fn start(&self, index: usize) -> usize { self.positions.get(index).copied().unwrap_or(self.length) }
    /// Original characters of a span, with the punctuation between them.
    fn original(&self, from: usize, to: usize) -> (usize, usize) {
        let start = self.start(from);
        (start, if from == to { start } else { self.positions[to - 1] + 1 })
    }
    fn index(&self, position: usize) -> usize { self.positions.partition_point(|&p| p < position) }
}

fn changed(left: &[char], right: &[char]) -> Vec<Opcode> {
    opcodes(left, right).into_iter().filter(|o| o.tag != Tag::Equal).collect()
}

/// Changed spans, without gaps where unrelated text happens to match.
///
/// Two different passages often share a few characters, such as a code that
/// occurs in both. When all matches between two changes are together much
/// shorter than either change, they are such coincidences, so they belong to
/// the change and must be marked too.
fn changed_spans(left: &[char], right: &[char]) -> Vec<[usize; 4]> {
    let size = |s: &[usize; 4]| (s[1] - s[0]).max(s[3] - s[2]);
    let mut spans: Vec<[usize; 4]> = Vec::new();
    for o in changed(left, right) {
        let mut current = [o.i, o.i2, o.j, o.j2];
        let (mut matched, mut index) = (0, spans.len());
        while index > 0 {
            index -= 1;
            let following = spans.get(index + 1).map_or(current[0], |s| s[0]);
            matched += following - spans[index][1];
            if matched * 4 > size(&current) { break; }
            if matched * 4 <= size(&spans[index]) {
                // The longer change may reach further back, so start again.
                current = [spans[index][0], current[1], spans[index][2], current[3]];
                spans.truncate(index);
                matched = 0;
            }
        }
        spans.push(current);
    }
    spans
}

/// One-based new pages whose text alignment needs review.
fn pages_needing_review(old: &[Vec<char>], new: &[Vec<char>], pairs: &Pairs) -> Vec<usize> {
    let flagged: BTreeSet<usize> = parallel(pairs.len(), |n| {
        let (left, right) = (&old[pairs[n].0], &new[pairs[n].1]);
        let similarity = ratio(left, right);
        let operations = changed(left, right);
        let tiny_deletions = operations.iter().filter(|o| o.tag == Tag::Delete && o.i2 - o.i <= 2).count();
        let long_insertion = operations.iter().any(|o| o.tag == Tag::Insert && o.j2 - o.j >= 15);
        similarity < 0.7 || (similarity > 0.9 && operations.len() >= 15) || (tiny_deletions >= 2 && long_insertion)
    }).into_iter().zip(pairs).filter(|(review, _)| *review).map(|(_, pair)| pair.1).collect();
    let paired: HashSet<usize> = pairs.iter().map(|p| p.1).collect();
    (0..new.len()).filter(|page| flagged.contains(page) || (!paired.contains(page)
        && (flagged.contains(&(page + 1)) || page.checked_sub(1).is_some_and(|p| flagged.contains(&p)))))
        .map(|page| page + 1).collect()
}

/// Lines moved between pages, or read at another place of the same page.
fn moved_lines(old: &[Vec<Char>], new: &[Vec<Char>], forward: &HashMap<usize, usize>) -> [HashSet<(usize, usize)>; 2] {
    type Found = HashMap<Vec<char>, Vec<(usize, std::ops::Range<usize>)>>;
    let line_end = |chars: &[Char], start: usize| (start + 1..chars.len())
        .find(|&i| (chars[i].r.y0 - chars[start].r.y0).abs() > 3.0).unwrap_or(chars.len());
    let lines = |pages: &[Vec<Char>]| {
        let mut found: Found = HashMap::new();
        for (page, chars) in pages.iter().enumerate() {
            let mut start = 0;
            while start < chars.len() {
                let end = line_end(chars, start);
                if end - start >= 4 { found.entry(characters(&chars[start..end])).or_default().push((page, start..end)); }
                start = end;
            }
        }
        found
    };
    // The line after a moved line, if it is too short to pair by itself.
    let short_tail = |chars: &[Char], start: usize| {
        let end = if start < chars.len() { line_end(chars, start) } else { start };
        if end - start < 4 { start..end } else { start..start }
    };
    let (left, right) = (lines(old), lines(new));
    let mut skips = [HashSet::new(), HashSet::new()];
    for (text, places) in &left {
        let ([(old_page, a)], Some([(new_page, b)])) = (&places[..], right.get(text).map(|p| &p[..])) else { continue };
        let (before, after) = (&old[*old_page], &new[*new_page]);
        let Some(&mapped) = forward.get(old_page) else { continue };
        if new_page.abs_diff(mapped) > 1 { continue; }
        if *new_page == mapped {
            // Only remove a matching line when both PDFs emit it late although
            // it stands above earlier text. Removing normal unchanged lines
            // can merge unrelated edits.
            let late = |chars: &[Char], line: &std::ops::Range<usize>| line.start as f64 >= chars.len() as f64 * 0.75
                && chars[..line.start].iter().any(|c| c.r.y0 > chars[line.start].r.y0 + 50.0);
            if !late(before, a) || !late(after, b) || !is_visually_identical(&before[a.clone()], &after[b.clone()]) { continue; }
        }
        skips[0].extend(a.clone().map(|i| (*old_page, i)));
        skips[1].extend(b.clone().map(|i| (*new_page, i)));
        // A sentence can end in a line of one or two characters. It moved with
        // the line above when both versions continue the same way.
        let (a, b) = (short_tail(before, a.end), short_tail(after, b.end));
        if characters(&before[a.clone()]) == characters(&after[b.clone()]) {
            skips[0].extend(a.map(|i| (*old_page, i)));
            skips[1].extend(b.map(|i| (*new_page, i)));
        }
    }
    skips
}

#[derive(Clone, Copy)]
struct Entry { page: usize, char: Char }

/// One version of the document while looking for false differences.
struct Side<'a> { pages: &'a [Vec<Char>], texts: &'a [Vec<char>], partner: &'a HashMap<usize, usize>, indexes: Vec<OnceCell<PositionIndex>> }

impl Side<'_> {
    fn near(&self, page: usize) -> impl Iterator<Item = usize> + '_ {
        [Some(page), page.checked_sub(1), Some(page + 1)].into_iter().flatten().filter(|p| *p < self.pages.len())
    }
    /// Whether every fragment still stands on the matching page of `other`.
    /// Returns false when a page has no match: there is no evidence then.
    fn found_in(&self, other: &Side, entries: &[Entry], by_position: bool) -> bool {
        let mut groups: Vec<(usize, Vec<Char>)> = Vec::new();
        for e in entries {
            match groups.last_mut() {
                Some((page, group)) if *page == e.page => group.push(e.char),
                _ => groups.push((e.page, vec![e.char])),
            }
        }
        groups.iter().all(|(page, group)| {
            let Some(&target) = self.partner.get(page) else { return false };
            let placed = by_position && other.near(target).any(|p|
                other.indexes[p].get_or_init(|| PositionIndex::new(&other.pages[p])).contains_all(group));
            placed || {
                let text = characters(group);
                let total = |side: &Side| side.texts.iter().map(|page| count(page, &text)).sum::<usize>();
                text.len() >= 4 && other.near(target).any(|p| find(&other.texts[p], &text, 0).is_some()) && total(other) >= total(self)
            }
        })
    }
}

/// Text of a segment with the page and place of every character.
fn flatten(pages: &[Vec<Char>], range: std::ops::Range<usize>, skip: &HashSet<(usize, usize)>) -> (Vec<char>, Vec<Entry>) {
    let entries: Vec<Entry> = range.flat_map(|page| pages[page].iter().enumerate()
        .filter(move |(i, _)| !skip.contains(&(page, *i))).map(move |(_, c)| Entry { page, char: *c })).collect();
    (entries.iter().map(|e| e.char.c).collect(), entries)
}

/// Join edits that are close together on both sides into one block.
fn group(operations: Vec<Opcode>, left: &Comparable, right: &Comparable) -> Vec<Opcode> {
    let mut result: Vec<Opcode> = Vec::new();
    for o in operations {
        if let Some(last) = result.last_mut() {
            // Measured in the original text, so skipped marks such as the dots
            // of a contents page still separate their lines.
            if left.start(o.i) - left.start(last.i2) <= 30 && right.start(o.j) - right.start(last.j2) <= 30 {
                *last = Opcode { tag: Tag::Replace, i: last.i, i2: o.i2, j: last.j, j2: o.j2 };
                continue;
            }
        }
        result.push(o);
    }
    result
}

fn marks(entries: &[Entry], positions: &[usize]) -> Vec<(usize, f64, f64, f64, f64)> {
    positions.iter().map(|&p| (entries[p].page, entries[p].char.r)).filter(|(_, r)| !r.is_empty())
        .map(|(page, R { x0, y0, x1, y1 })| (page, x0, y0, x1, y1)).collect()
}

pub(super) fn build(old: &PyDoc, new: &PyDoc, mut left: Pages, mut right: Pages, pairs: Pairs) -> Res<Report> {
    layout::normalize(old, new, &mut left, &mut right, &pairs);
    let (old_chars, new_chars) = (left.chars, right.chars);
    let old_texts: Vec<Vec<char>> = old_chars.iter().map(|c| characters(c)).collect();
    let new_texts: Vec<Vec<char>> = new_chars.iter().map(|c| characters(c)).collect();
    let (full_old, full_new) = (old_texts.concat(), new_texts.concat());
    let forward: HashMap<usize, usize> = pairs.iter().copied().collect();
    let reverse: HashMap<usize, usize> = pairs.iter().map(|&(a, b)| (b, a)).collect();
    let mut skips = moved_lines(&old_chars, &new_chars, &forward);

    // Similarity and same appearance of every pair, by new page.
    let similar: HashMap<usize, f64> = parallel(pairs.len(), |n| ratio(&old_texts[pairs[n].0], &new_texts[pairs[n].1]))
        .into_iter().zip(&pairs).map(|(value, pair)| (pair.1, value)).collect();
    let identical: HashSet<usize> = pairs.iter().filter(|(a, b)| is_visually_identical(&old_chars[*a], &new_chars[*b])).map(|p| p.1).collect();

    let mut anchors = vec![(0, 0)];
    anchors.extend(pairs.iter().filter(|(a, b)| *a > 0 && *b > 0 && similar[b] * 100.0 >= 85.0));
    anchors.push((old_chars.len(), new_chars.len()));
    let segments: Vec<Segment> = anchors.windows(2).map(|w| Segment { old: w[0].0..w[1].0, new: w[0].1..w[1].1 }).collect();
    let headers = layout::table_header_skips(old, new, &old_chars, &new_chars, &segments);
    for (skip, pages) in skips.iter_mut().zip(headers) {
        for (page, length) in pages { skip.extend((0..length).map(|i| (page, i))); }
    }

    // The slow alignments are independent of each other.
    let texts: Vec<_> = segments.iter().map(|s| {
        let same = s.old.len() == 1 && s.new.len() == 1 && reverse.get(&s.new.start) == Some(&s.old.start) && identical.contains(&s.new.start);
        (!same).then(|| {
            let (a, old_entries) = flatten(&old_chars, s.old.clone(), &skips[0]);
            let (b, new_entries) = flatten(&new_chars, s.new.clone(), &skips[1]);
            (Comparable::new(&a), Comparable::new(&b), a, b, old_entries, new_entries)
        })
    }).collect();
    let operations = parallel(texts.len(), |i| texts[i].as_ref().map(|(left, right, ..)| changed(&left.text, &right.text)));

    let old_side = Side { pages: &old_chars, texts: &old_texts, partner: &forward, indexes: (0..old_chars.len()).map(|_| OnceCell::new()).collect() };
    let new_side = Side { pages: &new_chars, texts: &new_texts, partner: &reverse, indexes: (0..new_chars.len()).map(|_| OnceCell::new()).collect() };
    let review_pages = pages_needing_review(&old_texts, &new_texts, &pairs);
    let mut changes = Vec::new();
    for (data, operations) in texts.iter().zip(operations) {
        let (Some((left, right, a, b, old_entries, new_entries)), Some(operations)) = (data, operations) else { continue };
        for o in group(operations, left, right) {
            let (i, i2) = left.original(o.i, o.i2);
            let (j, j2) = right.original(o.j, o.j2);
            let (old_value, new_value) = (&a[i..i2], &b[j..j2]);
            if old_value == new_value { continue; }

            // A phrase already present on the other side may have moved within
            // the page because of the reading order of the PDF.
            if o.tag == Tag::Insert && new_value.len() >= 4 && count(a, new_value) >= count(b, new_value) { continue; }
            if o.tag == Tag::Delete && old_value.len() >= 4 && count(b, old_value) >= count(a, old_value) { continue; }

            // A table row continued on the next page may repeat its short
            // label at the top. Compared without ignorable marks: a bracket
            // beside the page break must not shift the two sides by one.
            if o.tag == Tag::Insert && 0 < j && j < b.len() && (2..=12).contains(&new_value.len())
                && new_entries[j - 1].page != new_entries[j].page && new_entries[j].page == new_entries[j2 - 1].page
                && find(&b[j.saturating_sub(200)..j], new_value, 0).is_some() {
                let after = right.index(j2);
                let following = &right.text[after..(after + 8).min(right.text.len())];
                if following.len() >= 6 && left.text[left.index(i)..].starts_with(following) { continue; }
            }

            // Only words, numbers and meaningful symbols are content.
            let (left_from, left_to) = (left.index(i), left.index(i2));
            let (right_from, right_to) = (right.index(j), right.index(j2));
            let (left_text, right_text) = (&left.text[left_from..left_to], &right.text[right_from..right_to]);
            if left_text == right_text { continue; }

            // Table labels can be emitted twice before a cell in one PDF, but
            // on opposite sides of a page break in the other. A long identical
            // continuation and equal counts in the whole document are needed,
            // so a condition that was really removed is still reported.
            if o.tag == Tag::Delete && (2..=12).contains(&old_value.len()) {
                let contextual = &a[i..(i2 + 20).min(a.len())];
                let nearby = &b[j.saturating_sub(old_value.len() + 4)..(j + 20).min(b.len())];
                if contextual.len() - old_value.len() >= 15 && find(nearby, contextual, 0).is_some()
                    && count(&full_old, contextual) == count(&full_new, contextual)
                    && count(&full_new, old_value) >= count(&full_old, old_value) { continue; }
            }

            let (old_part, new_part) = (&old_entries[i..i2], &new_entries[j..j2]);
            let both = !old_part.is_empty() && !new_part.is_empty();
            if old_side.found_in(&new_side, old_part, both) && new_side.found_in(&old_side, new_part, both) { continue; }

            // A missing side takes the page where the text would stand.
            let pages_of = |part: &[Entry], all: &[Entry], at: usize| -> Vec<usize> {
                if part.is_empty() { all.get(at.min(all.len().saturating_sub(1))).map(|e| e.page).into_iter().collect() }
                else { part.iter().map(|e| e.page).collect::<BTreeSet<_>>().into_iter().collect() }
            };
            let (old_pages, new_pages) = (pages_of(old_part, old_entries, i), pages_of(new_part, new_entries, j));
            // Skip only when every page on both sides belongs to an identical pair.
            let partners: Option<BTreeSet<usize>> = new_pages.iter().map(|p| reverse.get(p).copied()).collect();
            if !old_pages.is_empty() && !new_pages.is_empty() && new_pages.iter().all(|p| identical.contains(p))
                && partners.is_some_and(|p| p.into_iter().eq(old_pages.iter().copied())) { continue; }

            let confidence = new_pages.iter().filter_map(|p| similar.get(p)).copied().reduce(f64::min).unwrap_or(0.6);
            let spans = changed_spans(left_text, right_text);
            let one_based = |pages: Vec<usize>| pages.into_iter().map(|p| p + 1).collect::<Vec<_>>();
            let new_pages = one_based(new_pages);
            let string = |text: &[char]| text.iter().collect::<String>();
            changes.push(Change {
                kind: match o.tag { Tag::Insert => "新增", Tag::Delete => "刪除", _ => "修改" }.into(),
                review: new_pages.iter().any(|p| review_pages.contains(p)),
                old_pages: one_based(old_pages),
                new_pages,
                old_text: string(old_value),
                new_text: string(new_value),
                old_before: string(&a[i.saturating_sub(50)..i]),
                old_after: string(&a[i2..(i2 + 50).min(a.len())]),
                new_before: string(&b[j.saturating_sub(50)..j]),
                new_after: string(&b[j2..(j2 + 50).min(b.len())]),
                confidence: if confidence >= 0.9 { "High" } else if confidence >= 0.75 { "Medium" } else { "Low" }.into(),
                old_marks: spans.iter().flat_map(|s| marks(old_entries, &left.positions[left_from + s[0]..left_from + s[1]])).collect(),
                new_marks: spans.iter().flat_map(|s| marks(new_entries, &right.positions[right_from + s[2]..right_from + s[3]])).collect(),
            });
        }
    }
    Ok(Report {
        schema_version: SCHEMA_VERSION,
        old_page_count: old_chars.len(),
        new_page_count: new_chars.len(),
        matching_pages: layout::ascending_pairs(pairs.iter().map(|&(a, b)| (a as i64 + 1, b as i64 + 1)).collect()),
        changed_pages: changes.iter().flat_map(|c| &c.new_pages).copied().collect::<BTreeSet<_>>().into_iter().collect(),
        review_pages,
        changes,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn kept(text: &str) -> String { Comparable::new(&text.chars().collect::<Vec<_>>()).text.iter().collect() }

    #[test]
    fn punctuation_is_ignored_but_not_inside_numbers_and_codes() {
        assert_eq!(kept("（一）收錄、個案。"), "一收錄個案");
        assert_eq!(kept("1.5"), "1.5");
        assert_eq!(kept("C50.1"), "C50.1");
        assert_eq!(kept("p<.05"), "p<.05");
        assert_eq!(kept("ER–"), "ER-");
        assert_eq!(kept("well-known"), "wellknown");
        assert_eq!(kept("1–3"), "1-3");
        assert_eq!(kept("≥10%"), "≥10%");
    }

    #[test]
    fn chance_matches_inside_a_rewritten_passage_are_marked_too() {
        let chars = |t: &str| t.chars().collect::<Vec<_>>();
        assert_eq!(changed_spans(&chars("甲乙丙丁X戊己庚辛"), &chars("子丑寅卯X辰巳午未")), vec![[0, 9, 0, 9]]);
        assert_eq!(changed_spans(&chars("收錄規則說明A結束"), &chars("收錄規則說明B結束")), vec![[6, 7, 6, 7]]);
    }
}
