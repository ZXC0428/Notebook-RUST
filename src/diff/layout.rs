//! Remove layout effects from page text before two versions are compared.
//!
//! A new page break moves running headers, footers and reprinted table headers
//! to another place in the text, and one extra name shifts a side-by-side
//! list. None of these is a content change. Everything here is recognised by
//! repetition and position, never by specific words.

use super::{characters, find, levenshtein::distance, parallel, tables::{find_tables, Table}, Char, Pages, Pairs};
use crate::{py_unicode::{digit_value, is_digit, is_word}, pyalgo::isdigit, pymu::PyDoc};
use mupdf::drawing::DrawingItem;
use std::collections::{BTreeSet, HashMap, HashSet};

/// Share of the page height that may hold a header or footer.
const MARGIN: f64 = 0.1;
/// Pages searched for the neighbouring page numbers.
const NEARBY: usize = 4;
/// An unnumbered header must appear on this many pages.
const REPEATS: usize = 3;

fn round(value: f64) -> i64 { value.round_ties_even() as i64 }
fn lowest(values: impl Iterator<Item = f64>) -> f64 { values.fold(f64::INFINITY, f64::min) }
fn highest(values: impl Iterator<Item = f64>) -> f64 { values.fold(f64::NEG_INFINITY, f64::max) }

/// Split a page's reading order into lines of character indexes.
fn lines(chars: &[Char]) -> Vec<Vec<usize>> {
    let mut result: Vec<Vec<usize>> = Vec::new();
    for index in 0..chars.len() {
        match result.last_mut() {
            Some(line) if (chars[index].r.y0 - chars[index - 1].r.y0).abs() <= 4.0 => line.push(index),
            _ => result.push(vec![index]),
        }
    }
    result
}

/// The outermost row of a page margin, left to right.
fn margin_row(chars: &[Char], height: f64, top: bool) -> Vec<usize> {
    let zone: Vec<usize> = (0..chars.len())
        .filter(|&i| if top { chars[i].r.y0 < height * MARGIN } else { chars[i].r.y0 > height * (1.0 - MARGIN) }).collect();
    if zone.is_empty() { return zone; }
    let tops = zone.iter().map(|&i| chars[i].r.y0);
    let edge = if top { lowest(tops) } else { highest(tops) };
    let mut row: Vec<usize> = zone.into_iter().filter(|&i| (chars[i].r.y0 - edge).abs() <= 5.0).collect();
    row.sort_by(|&a, &b| chars[a].r.x0.total_cmp(&chars[b].r.x0));
    // Text overlapping this row belongs to the body, such as a wrapped cell.
    let first = lowest(row.iter().map(|&i| chars[i].r.y0));
    let last = highest(row.iter().map(|&i| chars[i].r.y1));
    let inside: HashSet<usize> = row.iter().copied().collect();
    if chars.iter().enumerate().any(|(i, c)| c.r.y0 < last - 1.0 && c.r.y1 > first + 1.0 && !inside.contains(&i)) { return Vec::new(); }
    row
}

/// Whether nothing but a word for "page" and punctuation is left.
fn only_page_words(rest: &[char]) -> bool {
    let text: String = rest.iter().collect();
    matches!(text.trim_matches(|c| c == '_' || !is_word(c)).to_lowercase().as_str(), "" | "第頁" | "page" | "p")
}

/// (number, remaining text) for numbers set apart like a page number.
fn page_numbers(chars: &[Char], row: &[usize]) -> Vec<(i64, Vec<char>)> {
    let text: Vec<char> = row.iter().map(|&i| chars[i].c).collect();
    let digits = |from: usize| text[from..].iter().take(4).take_while(|c| is_digit(**c)).count();
    let split = |start: usize, end: usize| {
        let number = text[start..end].iter().fold(0, |n, c| n * 10 + digit_value(*c).unwrap_or(0) as i64);
        (number, [&text[..start], &text[end..]].concat())
    };
    let mut spans = Vec::new();
    if digits(0) > 0 { spans.push((0, digits(0))); }
    let tail = text.iter().rev().take(4).take_while(|c| is_digit(**c)).count();
    if tail > 0 && !spans.contains(&(text.len() - tail, text.len())) { spans.push((text.len() - tail, text.len())); }
    let mut result = Vec::new();
    for (start, end) in spans {
        let (number, rest) = split(start, end);
        let gap = if start == 0 && end < row.len() { Some(end) } else if start > 0 { Some(start) } else { None };
        let apart = gap.is_none_or(|at| {
            let (left, right) = (chars[row[at - 1]].r, chars[row[at]].r);
            right.x0 - left.x1 > left.height() * 3.0
        });
        if apart || only_page_words(&rest) { result.push((number, rest)); }
    }
    let mut start = 0;
    while start < text.len() {
        let length = digits(start);
        if length > 0 && start > 0 && start + length < text.len() {
            let (number, rest) = split(start, start + length);
            if only_page_words(&rest) { result.push((number, rest)); }
        }
        start += length.max(1);
    }
    result
}

struct Header { row: Vec<usize>, key: Vec<char>, numbered: bool }

/// The header of every page. Only a number that counts up with the pages is
/// left out of the text, so a year or chapter number is still compared.
fn margin_headers(pages: &Pages, top: bool) -> Vec<Option<Header>> {
    let rows: Vec<Vec<usize>> = pages.chars.iter().zip(&pages.heights).map(|(chars, height)| margin_row(chars, *height, top)).collect();
    let numbers: Vec<_> = pages.chars.iter().zip(&rows).map(|(chars, row)| page_numbers(chars, row)).collect();
    rows.into_iter().enumerate().map(|(page, row)| {
        if row.is_empty() { return None; }
        let nearby = page.saturating_sub(NEARBY)..(page + NEARBY + 1).min(numbers.len());
        let rest = numbers[page].iter().find(|(number, _)| nearby.clone()
            .filter(|&near| near != page && numbers[near].iter().any(|(other, _)| other - number == near as i64 - page as i64))
            .count() >= 2).map(|(_, rest)| rest.clone());
        let numbered = rest.is_some();
        let key = rest.unwrap_or_else(|| row.iter().map(|&i| pages.chars[page][i].c).collect());
        Some(Header { row, key, numbered })
    }).collect()
}

/// Find a known header, at its usual height, below or above other text.
fn known_header(chars: &[Char], known: &[(Vec<char>, BTreeSet<i64>)]) -> std::ops::Range<usize> {
    let text = characters(chars);
    for (key, heights) in known.iter().filter(|(key, _)| key.len() >= 4) {
        let mut from = 0;
        while let Some(start) = find(&text, key, from) {
            let found = start..start + key.len();
            if heights.iter().any(|y| chars[found.clone()].iter().all(|c| (c.r.y0 - *y as f64).abs() <= 5.0)) { return found; }
            from = start + 1;
        }
    }
    0..0
}

/// Leave out headers both versions have; keep one copy of any other header.
///
/// Both versions follow the same decision. Dropping a line from only one of
/// them would itself look like a difference.
fn drop_headers(old: &mut Pages, new: &mut Pages) {
    let mut skips = [vec![HashSet::new(); old.chars.len()], vec![HashSet::new(); new.chars.len()]];
    for top in [true, false] {
        let sides = [(&*old, margin_headers(old, top)), (&*new, margin_headers(new, top))];
        let own = sides.each_ref().map(|(pages, headers)| {
            // Without a page number, only a fixed height tells a header from
            // a table row that happens to be the last one on several pages.
            let mut places: HashMap<(&Vec<char>, i64), usize> = HashMap::new();
            let mut keys = HashSet::new();
            for (chars, header) in pages.chars.iter().zip(headers) {
                let Some(header) = header else { continue };
                if header.numbered { keys.insert(&header.key); }
                *places.entry((&header.key, round(chars[header.row[0]].r.y0 / 3.0))).or_default() += 1;
            }
            keys.extend(places.into_iter().filter(|(_, count)| *count >= REPEATS).map(|((key, _), _)| key));
            keys
        });
        for (side, (pages, headers)) in sides.iter().enumerate() {
            let mut usual: Vec<(Vec<char>, BTreeSet<i64>)> = Vec::new();
            for (chars, header) in pages.chars.iter().zip(headers) {
                let Some(header) = header.as_ref().filter(|h| own.iter().all(|keys| keys.contains(&h.key))) else { continue };
                let y = round(chars[header.row[0]].r.y0);
                match usual.iter_mut().find(|(key, _)| *key == header.key) {
                    Some((_, heights)) => { heights.insert(y); }
                    None => usual.push((header.key.clone(), BTreeSet::from([y]))),
                }
            }
            let mut seen = HashSet::new();
            for (page, (chars, header)) in pages.chars.iter().zip(headers).enumerate() {
                match header {
                    Some(Header { row, key, .. }) if key.is_empty() || own.iter().all(|keys| keys.contains(key))
                        || (own[side].contains(key) && seen.contains(key)) => skips[side][page].extend(row.iter().copied()),
                    _ => skips[side][page].extend(known_header(chars, &usual)),
                }
                seen.extend(header.as_ref().map(|h| &h.key));
            }
        }
    }
    for (pages, skips) in [old, new].into_iter().zip(skips) {
        for (chars, skip) in pages.chars.iter_mut().zip(skips) {
            let mut index = 0..;
            chars.retain(|_| !skip.contains(&index.next().unwrap()));
        }
    }
}

fn same_place(chars: &[Char], line: &[usize], others: &[Char], other: &[usize]) -> bool {
    line.len() == other.len() && line.iter().zip(other)
        .all(|(&a, &b)| chars[a].c == others[b].c && (chars[a].r.x0 - others[b].r.x0).abs() <= 2.0)
}

/// Whether text sits side by side, including cells that wrap downwards.
fn has_cells(chars: &[Char]) -> bool {
    chars.windows(2).any(|pair| {
        let (a, b) = (pair[0].r, pair[1].r);
        b.x0 - a.x1 > a.height() * 1.2 || (b.x0 > a.x1 && a.y0 - b.y0 > 5.0)
    })
}

/// `{page: n}`: the first n characters reprint a continued table header.
fn reprinted_table_headers(doc: &PyDoc, pages: &[Vec<Char>]) -> HashMap<usize, usize> {
    let bodies: Vec<_> = pages.iter().map(|chars| lines(chars)).collect();
    let mut tables: HashMap<usize, Vec<Table>> = HashMap::new();
    let mut headers = HashMap::new();
    for page in 1..pages.len() {
        let (current, previous) = (&bodies[page], &bodies[page - 1]);
        let Some(first) = current.first() else { continue };
        // The last copy on the previous page belongs to the table that can
        // continue here; an earlier table may share the same column titles.
        let Some(start) = (0..previous.len()).rev().find(|&i| same_place(&pages[page], first, &pages[page - 1], &previous[i])) else { continue };
        let new_top = lowest(first.iter().map(|&i| pages[page][i].r.y0));
        let Some(mut title_end) = tables.entry(page).or_insert_with(|| find_tables(doc, page)).iter()
            .find(|t| t.bbox.y0 - 3.0 <= new_top && new_top < t.title_bottom).map(|t| t.title_bottom) else { continue };
        // Text cannot cross a real row border. Where it does, wrapped title
        // cells of different heights were detected as separate rows.
        let mut rects: Vec<_> = pages[page].iter().map(|c| c.r).collect();
        rects.sort_by(|a, b| a.y0.total_cmp(&b.y0));
        for r in rects {
            if r.y0 + 1.0 < title_end && title_end < r.y1 - 1.0 { title_end = r.y1; }
        }
        // Only the title row can be a reprint. A data row that appears again
        // on the new page is content.
        let title = current.iter().take_while(|line| line.iter().all(|&i| pages[page][i].r.y1 <= title_end + 3.0)).count();
        let matches = start + title <= previous.len()
            && (0..title).all(|i| same_place(&pages[page], &current[i], &pages[page - 1], &previous[start + i]));
        let length: usize = current[..title].iter().map(Vec::len).sum();
        if !matches || length < 4 || !has_cells(&pages[page][..length]) { continue; }
        let old_top = lowest(previous[start..start + title].iter().flatten().map(|&i| pages[page - 1][i].r.y0));
        let last = highest(pages[page - 1].iter().map(|c| c.r.y1));
        if tables.entry(page - 1).or_insert_with(|| find_tables(doc, page - 1)).iter()
            .any(|t| t.bbox.y0 - 3.0 <= old_top && old_top < t.title_bottom && t.bbox.y1 >= last - 5.0) {
            headers.insert(page, length);
        }
    }
    headers
}

/// Where the second set of columns starts, and the height of the list.
#[derive(Clone, Copy)]
struct Gutter { x: f64, top: f64, bottom: f64 }

/// Find where a borderless list continues in a second set of columns.
///
/// Both halves must repeat the same column spacing (name, hospital | name,
/// hospital). In an ordinary table a row belongs together and is left alone.
fn folded_list_gutters(chars: &[Char]) -> Vec<Gutter> {
    let mut rows: Vec<Vec<usize>> = Vec::new();
    let mut numbers = HashMap::new();
    for (index, c) in chars.iter().enumerate() {
        let row = *numbers.entry(round(c.r.y0 / 4.0)).or_insert_with(|| { rows.push(Vec::new()); rows.len() - 1 });
        rows[row].push(index);
    }
    let mut starts = Vec::new();
    for row in &mut rows {
        row.sort_by(|&a, &b| chars[a].r.x0.total_cmp(&chars[b].r.x0));
        let mut cells = vec![row[0]];
        cells.extend(row.windows(2).filter(|p| chars[p[1]].r.x0 - chars[p[0]].r.x1 > chars[p[0]].r.height() * 0.6).map(|p| p[1]));
        if cells.len() < 4 || cells.len() % 2 != 0 || cells.iter().any(|&i| isdigit(chars[i].c.encode_utf8(&mut [0; 4]))) { continue; }
        let half = cells.len() / 2;
        let pitch = |i: usize| chars[cells[half + i]].r.x0 - chars[cells[i]].r.x0;
        if highest((0..half).map(pitch)) - lowest((0..half).map(pitch)) <= 12.0 {
            starts.push((chars[cells[half]].r.x0, chars[row[0]].r.y0));
        }
    }
    rows.sort_by(|a, b| chars[a[0]].r.y0.total_cmp(&chars[b[0]].r.y0));
    let mut result: Vec<Gutter> = Vec::new();
    for &(x, _) in &starts {
        let same: Vec<f64> = starts.iter().filter(|(other, _)| (other - x).abs() <= 3.0).map(|(_, y)| *y).collect();
        if same.len() < 5 || result.iter().any(|known| (x - known.x).abs() <= 3.0) { continue; }
        // The first half can be longer: keep its last rows with the list.
        let (top, mut bottom) = (lowest(same.iter().copied()), highest(same.iter().copied()));
        let spacing = (bottom - top) / (same.len() - 1) as f64;
        for row in &rows {
            let y = chars[row[0]].r.y0;
            if bottom + 3.0 < y && y <= bottom + spacing * 1.5 && row.iter().all(|&i| chars[i].r.x1 < x) { bottom = y; }
        }
        result.push(Gutter { x, top, bottom });
    }
    result
}

fn column_order(chars: &[Char], gutter: Gutter) -> Vec<Char> {
    let part = |c: &Char| {
        if c.r.y0 < gutter.top - 3.0 { 0 } else if c.r.y0 > gutter.bottom + 3.0 { 3 } else if c.r.x0 < gutter.x - 3.0 { 1 } else { 2 }
    };
    let mut result = chars.to_vec();
    result.sort_by_key(part);
    result
}

/// Whether lines are drawn between the columns, as in a real table.
fn has_vertical_rules(doc: &PyDoc, page: usize, chars: &[Char], gutter: Gutter) -> bool {
    let inside = || chars.iter().filter(|c| gutter.top <= c.r.y0 && c.r.y0 <= gutter.bottom);
    let (left, right) = (lowest(inside().map(|c| c.r.x0)), highest(inside().map(|c| c.r.x1)));
    let mut covered: HashMap<i64, f64> = HashMap::new();
    for item in doc.drawings(page).iter().flat_map(|d| &d.items) {
        let (edges, y0, y1) = match item {
            DrawingItem::Line(a, b) if (a.x as f64 - b.x as f64).abs() <= 1.0 => (vec![a.x], a.y.min(b.y), a.y.max(b.y)),
            DrawingItem::Rect { rect, .. } => (vec![rect.x0, rect.x1], rect.y0, rect.y1),
            _ => continue,
        };
        // A page background has edges outside the text, and shading behind one
        // entry covers a row or two. A table rule runs down the list.
        for x in edges.into_iter().map(f64::from).filter(|x| left + 5.0 < *x && *x < right - 5.0) {
            *covered.entry(round(x)).or_default() += ((y1 as f64).min(gutter.bottom) - (y0 as f64).max(gutter.top)).max(0.0);
        }
    }
    covered.values().any(|length| *length > (gutter.bottom - gutter.top) / 2.0)
}

fn read_folded_lists_by_column(old: &PyDoc, new: &PyDoc, left: &mut Pages, right: &mut Pages, pairs: &Pairs) {
    for &(old_page, new_page) in pairs {
        let (a, b) = (&left.chars[old_page], &right.chars[new_page]);
        let gutters = folded_list_gutters(a);
        if gutters.is_empty() { continue; }
        let others = folded_list_gutters(b);
        let before = distance(&characters(a), &characters(b));
        let better = gutters.into_iter().find_map(|gutter| {
            let other = *others.iter().find(|other| (other.x - gutter.x).abs() <= 10.0)?;
            if has_vertical_rules(old, old_page, a, gutter) || has_vertical_rules(new, new_page, b, other) { return None; }
            let (a, b) = (column_order(a, gutter), column_order(b, other));
            (2 * distance(&characters(&a), &characters(&b)) <= before).then_some((a, b))
        });
        if let Some((a, b)) = better.filter(|_| before > 0) {
            left.chars[old_page] = a;
            right.chars[new_page] = b;
        }
    }
}

/// Leave out running headers and read folded lists column by column.
pub(super) fn normalize(old: &PyDoc, new: &PyDoc, left: &mut Pages, right: &mut Pages, pairs: &Pairs) {
    drop_headers(left, right);
    read_folded_lists_by_column(old, new, left, right, pairs);
}

/// Old and new pages that are compared as one text.
#[derive(Clone)]
pub struct Segment { pub old: std::ops::Range<usize>, pub new: std::ops::Range<usize> }

/// Choose the reprinted table headers to leave out, segment by segment, as
/// `(page, number of characters)` of the old and the new version.
///
/// A header is left out only when that makes the two versions more alike.
/// Separate tables with the same titles are thus compared as they are.
pub fn table_header_skips(old: &PyDoc, new: &PyDoc, old_pages: &[Vec<Char>], new_pages: &[Vec<Char>], segments: &[Segment]) -> [Vec<(usize, usize)>; 2] {
    let headers = [reprinted_table_headers(old, old_pages), reprinted_table_headers(new, new_pages)];
    let pages = [old_pages, new_pages];
    let chosen = parallel(segments.len(), |i| {
        let ranges = [segments[i].old.clone(), segments[i].new.clone()];
        let found: Vec<(usize, usize)> = (0..2).flat_map(|side| ranges[side].clone().map(move |page| (side, page)))
            .filter(|(side, page)| headers[*side].contains_key(page)).collect();
        let mut chosen = HashSet::new();
        if found.is_empty() { return chosen; }
        let text = |side: usize, left_out: &HashSet<(usize, usize)>| ranges[side].clone().flat_map(|page| {
            let from = if left_out.contains(&(side, page)) { headers[side][&page] } else { 0 };
            pages[side][page][from..].iter().map(|c| c.c)
        }).collect::<Vec<char>>();
        let score = |left_out: &HashSet<(usize, usize)>| distance(&text(0, left_out), &text(1, left_out));
        let mut best = score(&chosen);
        let everything: HashSet<_> = found.iter().copied().collect();
        let all = score(&everything);
        if all < best { (chosen, best) = (everything, all); }
        let size = |side: usize| ranges[side].clone().map(|page| pages[side][page].len()).sum::<usize>() as f64;
        if size(0) * size(1) * (found.len() as f64) < 5e9 {
            for item in found {
                let mut trial = chosen.clone();
                if !trial.remove(&item) { trial.insert(item); }
                let value = score(&trial);
                // Ignore gains from chance matches.
                if value + 3 < best { (chosen, best) = (trial, value); }
            }
        }
        chosen
    });
    let mut skips = [Vec::new(), Vec::new()];
    for (side, page) in chosen.into_iter().flatten() { skips[side].push((page, headers[side][&page])); }
    skips
}

/// The longest run of (old page, new page) that moves forward on both sides.
pub fn ascending_pairs(mut pairs: Vec<(i64, i64)>) -> Vec<(i64, i64)> {
    pairs.sort_by_key(|&(old, new)| (old, -new));
    pairs.dedup();
    let mut tails: Vec<usize> = Vec::new();
    let mut previous = vec![None; pairs.len()];
    for index in 0..pairs.len() {
        let place = tails.partition_point(|&tail| pairs[tail].1 < pairs[index].1);
        if tails.get(place).is_some_and(|&tail| pairs[tail].1 == pairs[index].1) { continue; }
        previous[index] = place.checked_sub(1).map(|p| tails[p]);
        tails.truncate(tails.len().max(place));
        if place < tails.len() { tails[place] = index; } else { tails.push(index); }
    }
    let (mut result, mut index) = (Vec::new(), tails.last().copied());
    while let Some(i) = index { result.push(pairs[i]); index = previous[i]; }
    result.reverse();
    result
}

#[cfg(test)]
mod tests {
    use super::{super::row, *};

    fn text(chars: &[Char]) -> String { chars.iter().map(|c| c.c).collect() }
    fn pages(chars: Vec<Vec<Char>>) -> Pages { Pages { heights: vec![800.0; chars.len()], blank: chars.iter().map(Vec::is_empty).collect(), chars } }

    #[test]
    fn numbered_headers_are_left_out_of_both_versions() {
        let version = |first: usize| pages((0..5).map(|p| {
            [row("第三章收錄規則", 50.0, 20.0), row(&(first + p).to_string(), 400.0, 20.0), row("內文", 50.0, 300.0)].concat()
        }).collect());
        let (mut old, mut new) = (version(7), version(12));
        drop_headers(&mut old, &mut new);
        assert!(old.chars.iter().chain(&new.chars).all(|page| text(page) == "內文"));
    }

    #[test]
    fn a_changed_year_in_a_header_is_still_compared() {
        let version = |year: &str| pages((0..4).map(|_| [row(year, 50.0, 20.0), row("內文", 50.0, 300.0)].concat()).collect());
        let (mut old, mut new) = (version("113年版手冊"), version("115年版手冊"));
        drop_headers(&mut old, &mut new);
        assert_eq!(text(&old.chars[0]), "113年版手冊內文");
        assert_eq!(text(&new.chars[0]), "115年版手冊內文");
        assert_eq!(text(&new.chars[1]), "內文");
    }

    #[test]
    fn folded_lists_are_found_and_read_by_column() {
        let mut chars = Vec::new();
        for i in 0..6 {
            for (x, name) in [(0.0, "甲乙"), (60.0, "丙丁"), (200.0, "戊己"), (260.0, "庚辛")] { chars.extend(row(name, x, 100.0 + i as f64 * 20.0)); }
        }
        let gutters = folded_list_gutters(&chars);
        assert_eq!(gutters.len(), 1);
        assert_eq!(gutters[0].x, 200.0);
        assert!(text(&column_order(&chars, gutters[0])).starts_with("甲乙丙丁甲乙丙丁"));
    }

    #[test]
    fn scrolling_pairs_never_go_backwards() {
        assert_eq!(ascending_pairs(vec![(1, 1), (2, 9), (3, 2), (4, 3), (4, 3)]), vec![(1, 1), (3, 2), (4, 3)]);
        assert!(ascending_pairs(vec![]).is_empty());
    }
}
