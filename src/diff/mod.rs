//! Version comparison shown on the difference page, ported from
//! Notebook-Flask's `modules/mapping/{text_content,page_layout,pdf_diff}.py`.
//!
//! [`compare`] writes everything the page needs: the difference report and one
//! marked PDF per version. It is separate from `mapping`, whose CSV drives the
//! note transfer.

mod layout;
pub mod levenshtein;
mod pairing;
mod render;
mod report;
mod tables;
mod text_content;

pub use layout::ascending_pairs;
pub use report::{Change, Report, SCHEMA_VERSION};

use crate::pymu::{PyDoc, R};
use std::{error::Error, path::Path};

/// A comparable character and its position on the page.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Char { pub c: char, pub r: R }

/// Zero-based (old page, new page), ascending on both sides.
pub type Pairs = Vec<(usize, usize)>;

type Res<T> = Result<T, Box<dyn Error>>;

/// Characters of every page and the page heights.
pub(crate) struct Pages { chars: Vec<Vec<Char>>, heights: Vec<f64> }

fn read_pages(path: &Path) -> Result<Pages, String> {
    let doc = PyDoc::open(path).map_err(|e| e.to_string())?;
    let mut pages = Pages { chars: Vec::new(), heights: Vec::new() };
    for i in 0..doc.len() {
        pages.chars.push(text_content::page_characters(&doc, i));
        pages.heights.push(doc.rect(i).height());
    }
    Ok(pages)
}

fn read_both(old: &Path, new: &Path) -> Res<(Pages, Pages)> {
    let (left, right) = std::thread::scope(|scope| {
        let left = scope.spawn(|| read_pages(old));
        let right = read_pages(new);
        (left.join(), right)
    });
    Ok((left.map_err(|_| "reading the old PDF failed")??, right?))
}

/// Compare two PDFs and describe every difference.
pub fn build_report(old: &Path, new: &Path) -> Res<Report> {
    let (left, right) = read_both(old, new)?;
    let pairs = pairing::align_pages(&left.chars, &right.chars);
    report::build(&PyDoc::open(old)?, &PyDoc::open(new)?, left, right, pairs)
}

/// Compare two PDFs, then write the report and both marked PDFs.
pub fn compare(old: &Path, new: &Path, report_path: &Path, old_marked: &Path, new_marked: &Path) -> Res<Report> {
    let report = build_report(old, new)?;
    render::write_marked(old, &report, render::Side::Old, old_marked)?;
    render::write_marked(new, &report, render::Side::New, new_marked)?;
    // The report is written last: its presence means the PDFs are complete.
    let partial = report_path.with_extension("json.tmp");
    std::fs::write(&partial, serde_json::to_vec(&report)?)?;
    std::fs::rename(&partial, report_path)?;
    Ok(report)
}

/// `(0..count).map(work)` on several threads, in order.
fn parallel<T: Send>(count: usize, work: impl Fn(usize) -> T + Sync) -> Vec<T> {
    let threads = std::thread::available_parallelism().map_or(1, |n| n.get()).min(8).min(count.max(1));
    let next = std::sync::atomic::AtomicUsize::new(0);
    let mut found: Vec<(usize, T)> = std::thread::scope(|scope| {
        let handles: Vec<_> = (0..threads).map(|_| scope.spawn(|| {
            let mut part = Vec::new();
            loop {
                let i = next.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
                if i >= count { return part; }
                part.push((i, work(i)));
            }
        })).collect();
        handles.into_iter().flat_map(|h| h.join().expect("comparison thread")).collect()
    });
    found.sort_by_key(|(i, _)| *i);
    found.into_iter().map(|(_, value)| value).collect()
}

/// `text.find(part, from)`.
fn find(text: &[char], part: &[char], from: usize) -> Option<usize> {
    let first = *part.first()?;
    (from..(text.len() + 1).saturating_sub(part.len())).find(|&i| text[i] == first && text[i..].starts_with(part))
}

/// `text.count(part)` for a non-empty part.
fn count(text: &[char], part: &[char]) -> usize {
    let (mut total, mut from) = (0, 0);
    while let Some(at) = find(text, part, from) { total += 1; from = at + part.len(); }
    total
}

fn characters(chars: &[Char]) -> Vec<char> { chars.iter().map(|c| c.c).collect() }

/// `//` with a float divisor, as a grid cell number.
fn cell(value: f64, size: f64) -> i64 { (value / size).floor() as i64 }

/// The grid cell and its eight neighbours.
fn around(x: i64, y: i64) -> impl Iterator<Item = (i64, i64)> {
    (-1..=1).flat_map(move |dx| (-1..=1).map(move |dy| (x + dx, y + dy)))
}

#[cfg(test)]
pub(crate) fn row(text: &str, x: f64, y: f64) -> Vec<Char> {
    text.chars().enumerate().map(|(i, c)| {
        let left = x + i as f64 * 10.0;
        Char { c, r: R::new(left, y, left + 9.0, y + 10.0) }
    }).collect()
}
