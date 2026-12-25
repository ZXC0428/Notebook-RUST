//! Version mapping: a step-by-step port of `modules/mapping/mapping.py` and
//! `blank_pages.py` from Notebook-Flask.
//!
//! * Page body text follows PyMuPDF `page.get_text("text", clip=...)` with the
//!   10 % header/footer clip.
//! * TOC lines follow `pdfplumber` `page.extract_text()` (word and line
//!   clustering with 3 pt tolerances), rebuilt on MuPDF glyph positions.
//! * TOC matching uses rapidfuzz `extractOne` / `fuzz.ratio` semantics.
//! * Similarity is scikit-learn TF-IDF + cosine, aligned by the original DP.
//!
//! One deliberate, documented deviation: when several TOC rows share a new
//! start page, the original sorts them with numpy's unstable quicksort, so its
//! result depends on the CPU's SIMD sort. Here the order is deterministic (see
//! [`fix_new_end_pages`]); it reproduces the original output on the sample
//! handbooks.
use crate::{legacy_align, legacy_tfidf, py_unicode, pyset::PySet};
use mupdf::{Document, Font, Point, Quad, TextCharFlags, TextPageFlags, text_page::{TextBlockType, TextLine, TextChar}};
use regex::Regex;
use std::{collections::{BTreeMap, HashMap, HashSet}, error::Error, path::Path, sync::OnceLock};

#[derive(Clone, Debug)]
pub struct ExtractedPage {
    pub page: usize,
    /// `re.sub(r'\s+', ' ', page.get_text("text", clip)).strip()`; empty for blank pages.
    pub content: String,
}

/// An opened PDF: body text of every page, plus pdfplumber-style text
/// computed on demand for the pages the TOC step reads.
pub struct PdfText {
    pub pages: Vec<ExtractedPage>,
    document: Document,
    plumber: std::cell::RefCell<Vec<Option<std::rc::Rc<str>>>>,
}

impl PdfText {
    pub fn open(path: &Path) -> Result<Self, Box<dyn Error>> {
        let document = Document::open(&path.to_string_lossy().into_owned())?;
        let pages = extract_document(&document)?;
        let count = pages.len();
        Ok(PdfText { pages, document, plumber: std::cell::RefCell::new(vec![None; count]) })
    }

    pub fn len(&self) -> usize { self.pages.len() }
    pub fn is_empty(&self) -> bool { self.pages.is_empty() }

    /// pdfplumber `pdf.pages[index].extract_text() or ""` (zero-based index).
    pub fn plumber(&self, index: usize) -> std::rc::Rc<str> {
        if let Some(text) = &self.plumber.borrow()[index] { return text.clone(); }
        let text: std::rc::Rc<str> = plumber_page(&self.document, index).unwrap_or_default().into();
        self.plumber.borrow_mut()[index] = Some(text.clone());
        text
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum TocStatus { Matched, Modified, Deleted, Added }

impl TocStatus {
    pub fn as_str(self) -> &'static str {
        match self { TocStatus::Matched => "Matched", TocStatus::Modified => "Modified", TocStatus::Deleted => "Deleted", TocStatus::Added => "Added" }
    }
    fn is_match(self) -> bool { matches!(self, TocStatus::Matched | TocStatus::Modified) }
}

/// One row of the original `df_toc`.
#[derive(Clone, Debug)]
pub struct TocRow {
    pub old_title: Option<String>,
    pub new_title: Option<String>,
    pub similarity: Option<f64>,
    pub status: TocStatus,
    pub old_start: Option<i64>,
    pub old_end: Option<i64>,
    pub new_start: Option<i64>,
    pub new_end: Option<i64>,
}

#[derive(Clone, Debug)]
pub struct PageMatch {
    pub old_page: usize,
    pub new_page: usize,
    pub similarity: f64,
    pub mode: String,
}

/// One row of the mapping CSV written by `UseMapping`.
#[derive(Clone, Debug)]
pub struct MappingRow {
    pub old_page: usize,
    pub new_page: Option<usize>,
    pub similarity: f64,
    pub mode: String,
    pub confidence: &'static str,
    pub note: &'static str,
}

pub const MODE_BLANK_MATCH: &str = "Blank Page Match";
pub const MODE_BLANK_INSERTED: &str = "Blank Page Inserted";
pub const MODE_UNMATCHED: &str = "Unmatched";

pub struct MappingResult {
    pub toc: Vec<TocRow>,
    pub old_total: usize,
    pub new_total: usize,
    pub rows: Vec<MappingRow>,
    /// Final (shifted) page numbers of the blank pages inserted into the new PDF.
    pub inserted_pages: Vec<usize>,
}

// ---------------------------------------------------------------- extraction

pub fn extract_pages(path: &Path) -> Result<Vec<ExtractedPage>, Box<dyn Error>> {
    let document = Document::open(&path.to_string_lossy().into_owned())?;
    extract_document(&document)
}

fn extract_document(document: &Document) -> Result<Vec<ExtractedPage>, Box<dyn Error>> {
    let mut pages = Vec::new();
    for (index, page) in document.pages()?.enumerate() {
        let page = page?;
        let bounds = page.bounds()?;
        // PyMuPDF TEXTFLAGS_TEXT (ligatures, whitespace, clip, CID). The clip
        // flag drops glyphs hidden by clipping paths; the 10 % header/footer
        // rectangle is applied per character below, as JM_print_stext_page_as_text does.
        // PyMuPDF makes the clip rectangle the text page's media box, so glyphs
        // entirely outside it are dropped while the page is read (CLIP_RECT).
        let (w, h) = ((bounds.x1 - bounds.x0) as f64, (bounds.y1 - bounds.y0) as f64);
        let clip = [0.0_f32, (h * 0.1) as f32, w as f32, (h * (1.0 - 0.1)) as f32];
        let text_page = page.to_text_page_with_clip(TextPageFlags::PRESERVE_LIGATURES | TextPageFlags::PRESERVE_WHITESPACE
            | TextPageFlags::CLIP | TextPageFlags::CLIP_RECT | TextPageFlags::USE_CID_FOR_UNKNOWN_UNICODE,
            mupdf::Rect::new(clip[0], clip[1], clip[2], clip[3]))?;
        let mut raw = String::new();
        for block in text_page.blocks() {
            if block.r#type() != TextBlockType::Text { continue; }
            for line in block.lines() {
                let mut last_char = 0i32;
                for ch in line.chars() {
                    if char_overlaps(&line, &ch, &clip) {
                        let code = ch.code();
                        if let Some(c) = char::from_u32(code as u32) { raw.push(c); }
                        last_char = code;
                    }
                }
                if last_char != 10 && last_char > 0 { raw.push('\n'); }
            }
        }
        pages.push(ExtractedPage { page: index + 1, content: py_unicode::collapse_whitespace(&raw) });
    }
    Ok(pages)
}

pub(crate) fn rect_of(q: &Quad) -> [f32; 4] {
    let xs = [q.ul.x, q.ur.x, q.ll.x, q.lr.x];
    let ys = [q.ul.y, q.ur.y, q.ll.y, q.lr.y];
    [xs.iter().copied().fold(f32::INFINITY, f32::min), ys.iter().copied().fold(f32::INFINITY, f32::min),
     xs.iter().copied().fold(f32::NEG_INFINITY, f32::max), ys.iter().copied().fold(f32::NEG_INFINITY, f32::max)]
}

/// `JM_char_bbox` overlap test against the clip rectangle.
fn char_overlaps(line: &TextLine, ch: &TextChar, clip: &[f32; 4]) -> bool {
    let size = ch.size();
    let raw = rect_of(&ch.quad());
    // Characters far from the clip edges cannot change side when PyMuPDF
    // corrects the glyph height, so only those near an edge need the font.
    let margin = 2.0 * size.abs() + 1.0;
    let near_edge = (raw[1] - clip[1]).abs() < margin || (raw[3] - clip[1]).abs() < margin
        || (raw[1] - clip[3]).abs() < margin || (raw[3] - clip[3]).abs() < margin
        || (raw[0] - clip[0]).abs() < margin || (raw[2] - clip[2]).abs() < margin;
    let mut r = if near_edge { rect_of(&py_char_quad(line, ch)) } else { raw };
    let vertical = !matches!(line.wmode(), mupdf::WriteMode::Horizontal);
    if vertical && r[3] < r[1] + size { r[1] = r[3] - size; }
    !(r[0] >= clip[2] || r[1] >= clip[3] || r[2] <= clip[0] || r[3] <= clip[1])
}

/// PyMuPDF `JM_char_quad`: re-computes the quad when the font's ascender and
/// descender do not make sense.
pub(crate) fn py_char_quad(line: &TextLine, ch: &TextChar) -> Quad {
    let quad = ch.quad();
    if !matches!(line.wmode(), mupdf::WriteMode::Horizontal) { return quad; }
    let Some(font) = ch.font() else { return quad; };
    let (mut asc, mut dsc) = (font.ascender() as f64, font.descender() as f64);
    let fsize = ch.size() as f64;
    let mut asc_dsc = asc - dsc + 1e-5;
    if asc_dsc >= 1.0 { return quad; }
    if asc < 1e-3 { dsc = -0.1; asc = 0.9; asc_dsc = 1.0; }
    if asc_dsc < 1.0 { dsc /= asc_dsc; asc /= asc_dsc; }
    asc_dsc = asc - dsc;
    asc = asc * fsize / asc_dsc;
    dsc = dsc * fsize / asc_dsc;
    let dir = line.dir();
    let (c, s) = (dir.x as f64, dir.y as f64);
    let mut trm1 = [c, -s, s, c];
    let mut trm2 = [c, s, -s, c];
    if c == -1.0 { trm1[3] = 1.0; trm2[3] = 1.0; }
    let origin = ch.origin();
    let (ox, oy) = (origin.x as f64, origin.y as f64);
    let apply = |m: &[f64; 4], p: (f64, f64)| (p.0 * m[0] + p.1 * m[2], p.0 * m[1] + p.1 * m[3]);
    let mut pts: Vec<(f64, f64)> = [quad.ul, quad.ur, quad.ll, quad.lr].iter()
        .map(|p| apply(&trm1, (p.x as f64 - ox, p.y as f64 - oy))).collect();
    if c == 1.0 && pts[0].1 > 0.0 {
        pts[0].1 = asc; pts[1].1 = asc; pts[2].1 = dsc; pts[3].1 = dsc;
    } else {
        pts[0].1 = -asc; pts[1].1 = -asc; pts[2].1 = -dsc; pts[3].1 = -dsc;
    }
    if pts[2].0 < 0.0 { pts[2].0 = 0.0; pts[0].0 = 0.0; }
    if pts[3].0 - pts[2].0 < 1e-5 {
        if let Ok(glyph) = font.encode_character(ch.code()) {
            if glyph != 0 {
                if let Ok(advance) = font.advance_glyph(glyph) {
                    pts[3].0 = pts[2].0 + advance as f64 * fsize;
                    pts[1].0 = pts[3].0;
                }
            }
        }
    }
    let back: Vec<Point> = pts.iter().map(|p| { let (x, y) = apply(&trm2, *p); Point::new((x + ox) as f32, (y + oy) as f32) }).collect();
    Quad::new(back[0], back[1], back[2], back[3])
}

// ------------------------------------------------- pdfplumber text emulation

/// pdfminer keeps glyphs hidden by clipping paths, so this pass does not clip.
fn plumber_page(document: &Document, index: usize) -> Result<String, Box<dyn Error>> {
    let page = document.load_page(index as i32)?;
    let text_page = page.to_text_page(TextPageFlags::PRESERVE_LIGATURES | TextPageFlags::PRESERVE_WHITESPACE)?;
    let mut chars = Vec::new();
    for block in text_page.blocks() {
        if block.r#type() != TextBlockType::Text { continue; }
        for line in block.lines() {
            for ch in line.chars() { plumber_char(&line, &ch, &mut chars); }
        }
    }
    Ok(plumber_text(chars))
}

#[derive(Clone, Debug)]
struct PChar { text: char, x0: f64, x1: f64, top: f64, bottom: f64, upright: bool }

fn plumber_char(line: &TextLine, ch: &TextChar, out: &mut Vec<PChar>) {
    if ch.flags().contains(TextCharFlags::SYNTHETIC) { return; }
    let Some(text) = ch.char() else { return; };
    let r = rect_of(&ch.quad());
    let dir = line.dir();
    let upright = dir.x.abs() > 1e-3;
    let (mut top, mut bottom) = (r[1] as f64, r[3] as f64);
    if upright && dir.y.abs() < 1e-3 {
        // pdfminer: the glyph box runs from descent to descent + font size.
        let size = ch.size() as f64;
        let descent = ch.font().map_or(0.0, |f: Font| -(f.descender() as f64).abs());
        let baseline = ch.origin().y as f64;
        if dir.x > 0.0 {
            top = baseline - (1.0 + descent) * size;
            bottom = baseline - descent * size;
        } else {
            top = baseline + descent * size;
            bottom = baseline + (1.0 + descent) * size;
        }
    }
    out.push(PChar { text, x0: r[0] as f64, x1: r[2] as f64, top, bottom, upright });
}

/// `cluster_list` + `make_cluster_dict` of pdfplumber.
fn cluster_ids(values: &[f64], tolerance: f64) -> Vec<usize> {
    let mut distinct: Vec<f64> = values.to_vec();
    distinct.sort_by(|a, b| a.total_cmp(b));
    distinct.dedup();
    let mut ids: Vec<(f64, usize)> = Vec::with_capacity(distinct.len());
    let mut group = 0usize;
    for (i, v) in distinct.iter().enumerate() {
        if i > 0 && *v > distinct[i - 1] + tolerance { group += 1; }
        ids.push((*v, group));
    }
    values.iter().map(|v| ids[ids.partition_point(|(x, _)| x.total_cmp(v).is_lt())].1).collect()
}

fn ligature(c: char) -> Option<&'static str> {
    Some(match c { 'ﬀ' => "ff", 'ﬃ' => "ffi", 'ﬄ' => "ffl", 'ﬁ' => "fi", 'ﬂ' => "fl", 'ﬆ' | 'ﬅ' => "st", _ => return None })
}

const X_TOLERANCE: f64 = 3.0;
const Y_TOLERANCE: f64 = 3.0;

fn plumber_text(chars: Vec<PChar>) -> String {
    // (word top, chars of the word) in extraction order
    let mut words: Vec<(f64, Vec<PChar>)> = Vec::new();
    let mut start = 0;
    while start < chars.len() {
        let upright = chars[start].upright;
        let end = chars[start..].iter().position(|c| c.upright != upright).map_or(chars.len(), |n| start + n);
        let group = &chars[start..end];
        start = end;
        let keys: Vec<f64> = group.iter().map(|c| if upright { c.top } else { c.x0 }).collect();
        let ids = cluster_ids(&keys, if upright { Y_TOLERANCE } else { X_TOLERANCE });
        let mut order: Vec<usize> = (0..group.len()).collect();
        order.sort_by_key(|&i| ids[i]);
        let mut i = 0;
        while i < order.len() {
            let cluster = ids[order[i]];
            let mut line: Vec<&PChar> = Vec::new();
            while i < order.len() && ids[order[i]] == cluster { line.push(&group[order[i]]); i += 1; }
            if upright {
                line.sort_by(|a, b| a.x0.total_cmp(&b.x0));
            } else {
                line.sort_by(|a, b| a.top.total_cmp(&b.top).then(a.bottom.total_cmp(&b.bottom)));
            }
            let mut current: Vec<PChar> = Vec::new();
            for c in line {
                if py_unicode::is_space(c.text) {
                    if !current.is_empty() { words.push(word_of(std::mem::take(&mut current))); }
                    continue;
                }
                if let Some(prev) = current.last() {
                    let new_word = if upright {
                        c.x0 < prev.x0 || c.x0 > prev.x1 + X_TOLERANCE || (c.top - prev.top).abs() > Y_TOLERANCE
                    } else {
                        c.top < prev.top || c.top > prev.bottom + Y_TOLERANCE || (c.x0 - prev.x0).abs() > X_TOLERANCE
                    };
                    if new_word { words.push(word_of(std::mem::take(&mut current))); }
                }
                current.push(c.clone());
            }
            if !current.is_empty() { words.push(word_of(current)); }
        }
    }
    let tops: Vec<f64> = words.iter().map(|(t, _)| *t).collect();
    let ids = cluster_ids(&tops, Y_TOLERANCE);
    let mut out = String::new();
    for (k, (_, word)) in words.iter().enumerate() {
        if k > 0 { out.push(if ids[k] == ids[k - 1] { ' ' } else { '\n' }); }
        for c in word {
            match ligature(c.text) { Some(s) => out.push_str(s), None => out.push(c.text) }
        }
    }
    out
}

fn word_of(chars: Vec<PChar>) -> (f64, Vec<PChar>) {
    (chars.iter().map(|c| c.top).fold(f64::INFINITY, f64::min), chars)
}

// ----------------------------------------------------------------- TOC

fn toc_regex() -> &'static Regex {
    static RE: OnceLock<Regex> = OnceLock::new();
    RE.get_or_init(|| {
        let s = py_unicode::regex_class(py_unicode::PY_SPACE);
        let d = py_unicode::regex_class(py_unicode::PY_DIGIT);
        Regex::new(&format!(r"(?m)^(.*?)[{s}]+([{d}]+)$")).expect("TOC pattern")
    })
}

fn py_int(digits: &str) -> i64 {
    let mut value: i64 = 0;
    for c in digits.chars() {
        let d = py_unicode::digit_value(c).unwrap_or(0) as i64;
        value = value.saturating_mul(10).saturating_add(d);
    }
    value.min(i64::MAX / 4)
}

/// `_extract_toc` of the original with `toc_pages="auto"`, `offset_input="auto"`.
fn extract_toc(pdf: &PdfText) -> Vec<(String, i64)> {
    let re = toc_regex();
    let total = pdf.len();
    let toc_pages: Vec<usize> = (0..total.min(15)).filter(|&i| re.captures_iter(&pdf.plumber(i)).count() > 3).map(|i| i + 1).collect();
    let mut raw: Vec<(String, i64)> = Vec::new();
    for &p in &toc_pages {
        let text = pdf.plumber(p - 1);
        for caps in re.captures_iter(&text) {
            let title = caps[1].trim_end_matches(|c: char| c == '.' || c == '．' || c == '。' || py_unicode::is_space(c));
            let title = py_unicode::strip(title);
            if title.chars().count() > 1 { raw.push((title.to_owned(), py_int(&caps[2]))); }
        }
    }
    if !raw.is_empty() {
        let first = toc_pages.last().copied().unwrap_or(0);
        let mut offsets = Vec::new();
        for (title, page_ref) in raw.iter().take(5) {
            if let Some(i) = (first..total).find(|&i| pdf.plumber(i).contains(title.as_str())) {
                offsets.push((i + 1) as i64 - page_ref);
            }
        }
        // max(set(offsets), key=offsets.count): first maximum in CPython set order
        let mut offset = 0i64;
        let mut best_count = 0usize;
        for candidate in PySet::from_iter_values(offsets.iter().copied()).iter() {
            let count = offsets.iter().filter(|o| **o == candidate).count();
            if count > best_count { best_count = count; offset = candidate; }
        }
        for (_, page_ref) in &mut raw { *page_ref += offset; }
    }
    raw
}

/// `re.sub(r"^\d+(\.\d+)*\s*", "", text).strip()`
fn clean_title(text: &str) -> String {
    let chars: Vec<char> = text.chars().collect();
    let mut i = 0;
    while i < chars.len() && py_unicode::is_digit(chars[i]) { i += 1; }
    if i == 0 { return py_unicode::strip(text).to_owned(); }
    loop {
        if i + 1 < chars.len() && chars[i] == '.' && py_unicode::is_digit(chars[i + 1]) {
            i += 1;
            while i < chars.len() && py_unicode::is_digit(chars[i]) { i += 1; }
        } else { break; }
    }
    while i < chars.len() && py_unicode::is_space(chars[i]) { i += 1; }
    py_unicode::strip(&chars[i..].iter().collect::<String>()).to_owned()
}

/// rapidfuzz `fuzz.ratio` (normalised Indel similarity × 100).
pub fn ratio(a: &str, b: &str) -> f64 {
    let (a, b): (Vec<char>, Vec<char>) = (a.chars().collect(), b.chars().collect());
    let maximum = a.len() + b.len();
    let mut previous = vec![0usize; b.len() + 1];
    for ca in &a {
        let mut current = vec![0usize; b.len() + 1];
        for (j, cb) in b.iter().enumerate() {
            current[j + 1] = if ca == cb { previous[j] + 1 } else { current[j].max(previous[j + 1]) };
        }
        previous = current;
    }
    let distance = maximum - 2 * previous[b.len()];
    let norm_dist = if maximum > 0 { distance as f64 / maximum as f64 } else { 0.0 };
    (1.0 - norm_dist) * 100.0
}

/// rapidfuzz `process.extractOne(query, choices, scorer=fuzz.ratio)`: index and score.
fn extract_one(query: &str, choices: &[String]) -> Option<(usize, f64)> {
    let mut best: Option<(usize, f64)> = None;
    for (i, choice) in choices.iter().enumerate() {
        let score = if query.is_empty() { 0.0 } else { ratio(query, choice) };
        if best.is_none_or(|(_, s)| score > s) { best = Some((i, score)); }
        if score == 100.0 { break; }
    }
    best
}

pub fn toc_mapping(old_pdf: &PdfText, new_pdf: &PdfText) -> (Vec<TocRow>, usize, usize) {
    let old_raw = extract_toc(old_pdf);
    let new_raw = extract_toc(new_pdf);
    let old_total = old_pdf.len();
    let new_total = new_pdf.len();
    let old_titles: Vec<String> = old_raw.iter().map(|(t, _)| clean_title(t)).collect();
    let new_titles: Vec<String> = new_raw.iter().map(|(t, _)| clean_title(t)).collect();
    let mut rows = Vec::new();
    let mut matched_new: HashSet<String> = HashSet::new();
    for (i, item) in old_titles.iter().enumerate() {
        let old_start = old_raw[i].1;
        let old_end = old_raw.get(i + 1).map_or(old_total as i64, |(_, p)| p - 1);
        let (mut matched, mut score, mut status) = (None, 0.0, TocStatus::Deleted);
        if let Some((idx, s)) = extract_one(item, &new_titles) {
            if s == 100.0 { matched = Some(idx); score = s; status = TocStatus::Matched; }
            else if s > 70.0 { matched = Some(idx); score = s; status = TocStatus::Modified; }
        }
        let (mut new_title, mut new_start, mut new_end) = (None, None, None);
        if let Some(idx) = matched {
            let title = new_titles[idx].clone();
            matched_new.insert(title.clone());
            if !title.is_empty() {
                // new_titles.index(match): the first occurrence of that title
                let first = new_titles.iter().position(|t| *t == title).unwrap_or(idx);
                new_start = Some(new_raw[first].1);
                new_end = Some(new_raw.get(first + 1).map_or(new_total as i64, |(_, p)| p - 1));
            }
            new_title = Some(title);
        }
        rows.push(TocRow { old_title: Some(item.clone()), new_title, similarity: Some(score), status,
            old_start: Some(old_start), old_end: Some(old_end), new_start, new_end });
    }
    for (i, item) in new_titles.iter().enumerate() {
        if matched_new.contains(item) { continue; }
        rows.push(TocRow { old_title: None, new_title: Some(item.clone()), similarity: None, status: TocStatus::Added,
            old_start: None, old_end: None, new_start: Some(new_raw[i].1),
            new_end: Some(new_raw.get(i + 1).map_or(new_total as i64, |(_, p)| p - 1)) });
    }
    fix_new_end_pages(&mut rows, new_total as i64);
    (rows, old_total, new_total)
}

/// "修正已匹配章節的 New_End_Page": each matched section ends where the next
/// one (ordered by new start page) begins.
///
/// The original orders rows with equal start pages by numpy's unstable
/// quicksort, which differs between CPUs. Here ties keep TOC order, except that
/// a heading repeated word for word in a later chapter (which the original
/// points at the *first* matching new heading) is ordered before the first
/// occurrence, so it does not take that chapter's page range.
fn fix_new_end_pages(rows: &mut [TocRow], new_total: i64) {
    let mut seen: HashSet<(Option<String>, Option<String>)> = HashSet::new();
    let mut order: Vec<(i64, u8, usize)> = Vec::new();
    for (i, row) in rows.iter().enumerate() {
        if !row.status.is_match() { continue; }
        let Some(start) = row.new_start else { continue };
        let repeat = !seen.insert((row.old_title.clone(), row.new_title.clone()));
        order.push((start, if repeat { 0 } else { 1 }, i));
    }
    order.sort_by_key(|&(start, rank, _)| (start, rank));
    for k in 0..order.len() {
        let end = order.get(k + 1).map_or(new_total, |&(start, _, _)| start - 1);
        rows[order[k].2].new_end = Some(end);
    }
}

// -------------------------------------------------------------- alignment

/// `dp_align` of the original. `old_pages` / `new_pages` hold content pages only.
pub fn align_pages(old_pages: &[ExtractedPage], new_pages: &[ExtractedPage], toc_rows: &[TocRow]) -> Result<Vec<PageMatch>, Box<dyn Error>> {
    if old_pages.is_empty() || new_pages.is_empty() { return Ok(Vec::new()); }
    let old_docs: Vec<&str> = old_pages.iter().map(|p| p.content.as_str()).collect();
    let new_docs: Vec<&str> = new_pages.iter().map(|p| p.content.as_str()).collect();
    let mut scores = legacy_tfidf::cosine_matrix(&old_docs, &new_docs);
    let section_of = |page: usize| toc_rows.iter().find(|r| r.status.is_match()
        && r.old_start.is_some_and(|s| s <= page as i64) && r.old_end.is_some_and(|e| e >= page as i64));
    for (i, old) in old_pages.iter().enumerate() {
        if let Some(row) = section_of(old.page) {
            let (ns, ne) = (row.new_start.unwrap_or(0), row.new_end.unwrap_or(0));
            for (j, new) in new_pages.iter().enumerate() {
                if !(ns <= new.page as i64 && new.page as i64 <= ne) { scores[i][j] -= 5.0; }
            }
        }
    }
    let path = legacy_align::align(&scores)?;
    Ok(old_pages.iter().enumerate().map(|(i, old)| PageMatch {
        old_page: old.page,
        new_page: new_pages[path[i]].page,
        similarity: py_round4(scores[i][path[i]]),
        mode: match section_of(old.page) {
            Some(row) => format!("Local (TOC: {})", row.new_title.as_deref().unwrap_or("")),
            None => "Global".to_owned(),
        },
    }).collect())
}

/// Python `round(x, 4)`.
pub fn py_round4(x: f64) -> f64 { format!("{x:.4}").parse().unwrap_or(x) }

/// Python `repr(float)` for the values written to the mapping CSV.
pub fn py_float_repr(x: f64) -> String { format!("{x:?}") }

// ------------------------------------------------------------ UseMapping

/// `UseMapping` without writing files: TOC, alignment, blank pages and the CSV rows.
pub fn use_mapping(old_path: &Path, new_path: &Path) -> Result<MappingResult, Box<dyn Error>> {
    let old_pdf = PdfText::open(old_path)?;
    let new_pdf = PdfText::open(new_path)?;
    use_mapping_pdfs(&old_pdf, &new_pdf)
}

pub fn use_mapping_pdfs(old_pdf: &PdfText, new_pdf: &PdfText) -> Result<MappingResult, Box<dyn Error>> {
    let (toc, old_total, new_total) = toc_mapping(old_pdf, new_pdf);
    let (old_pages, new_pages) = (&old_pdf.pages, &new_pdf.pages);
    let old_content: Vec<ExtractedPage> = old_pages.iter().filter(|p| !p.content.is_empty()).cloned().collect();
    let new_content: Vec<ExtractedPage> = new_pages.iter().filter(|p| !p.content.is_empty()).cloned().collect();
    let old_blanks: Vec<i64> = old_pages.iter().filter(|p| p.content.is_empty()).map(|p| p.page as i64).collect();
    let new_blanks: Vec<i64> = new_pages.iter().filter(|p| p.content.is_empty()).map(|p| p.page as i64).collect();
    let matches = align_pages(&old_content, &new_content, &toc)?;
    let mapping: Vec<(i64, i64)> = matches.iter().map(|m| (m.old_page as i64, m.new_page as i64)).collect();
    let (blank_matches, inserts, shifts) = crate::plan_blank_pages(&old_blanks, &new_blanks, &mapping, new_total as i64);
    let shift: HashMap<i64, i64> = shifts.into_iter().collect();
    let content: HashMap<usize, &PageMatch> = matches.iter().map(|m| (m.old_page, m)).collect();
    let blank_match: HashMap<i64, i64> = blank_matches.into_iter().collect();
    let blank_insert: BTreeMap<i64, i64> = inserts.iter().copied().collect();
    let mut positions: Vec<i64> = inserts.iter().map(|(_, after)| *after).collect();
    positions.sort_unstable();
    let mut rows = Vec::with_capacity(old_total);
    let mut inserted_pages = Vec::new();
    for old_page in 1..=old_total {
        let key = old_page as i64;
        if let Some(m) = content.get(&old_page) {
            let adjusted = shift.get(&(m.new_page as i64)).copied().unwrap_or(m.new_page as i64);
            let sim = m.similarity;
            let confidence = if sim >= 0.8 { "High" } else if sim >= 0.5 { "Medium" } else { "Low" };
            rows.push(MappingRow { old_page, new_page: Some(adjusted as usize), similarity: sim, mode: m.mode.clone(), confidence, note: "" });
        } else if let Some(page) = blank_match.get(&key) {
            let adjusted = shift.get(page).copied().unwrap_or(*page);
            rows.push(MappingRow { old_page, new_page: Some(adjusted as usize), similarity: 1.0, mode: MODE_BLANK_MATCH.into(), confidence: "High", note: "Blank Page" });
        } else if let Some(&after) = blank_insert.get(&key) {
            let prior = positions.iter().filter(|p| **p < after).count() as i64;
            let rank = blank_insert.iter().filter(|(op, a)| **a == after && **op < key).count() as i64;
            let adjusted = (after + prior + rank + 1) as usize;
            inserted_pages.push(adjusted);
            rows.push(MappingRow { old_page, new_page: Some(adjusted), similarity: 1.0, mode: MODE_BLANK_INSERTED.into(), confidence: "High", note: "Blank Page Added" });
        } else {
            rows.push(MappingRow { old_page, new_page: None, similarity: 0.0, mode: MODE_UNMATCHED.into(), confidence: "Low", note: "" });
        }
    }
    Ok(MappingResult { toc, old_total, new_total, rows, inserted_pages })
}

/// Write the rows like `result_df.to_csv(output_csv, index=False, encoding="utf-8-sig")`.
pub fn write_mapping_csv(path: &Path, rows: &[MappingRow]) -> Result<(), Box<dyn Error>> {
    let file = std::fs::File::create(path)?;
    let mut file = std::io::BufWriter::new(file);
    std::io::Write::write_all(&mut file, "\u{feff}".as_bytes())?;
    let mut writer = csv::WriterBuilder::new().terminator(csv::Terminator::CRLF).from_writer(file);
    writer.write_record(["Old_Page", "New_Page", "Similarity", "Mode", "Confidence", "Note"])?;
    for row in rows {
        writer.write_record([row.old_page.to_string(), row.new_page.map(|p| p.to_string()).unwrap_or_default(),
            py_float_repr(row.similarity), row.mode.clone(), row.confidence.to_owned(), row.note.to_owned()])?;
    }
    writer.flush()?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn title_cleaning_follows_the_original_regex() {
        assert_eq!(clean_title("1.2.3 前言"), "前言");
        assert_eq!(clean_title("12前言"), "前言");
        assert_eq!(clean_title("1. 前言"), ". 前言");
        assert_eq!(clean_title(" 前言 "), "前言");
    }
    #[test]
    fn ratio_matches_rapidfuzz() {
        assert_eq!(ratio("abcdefghij", "abcdefgxyz"), (1.0 - 6.0 / 20.0) * 100.0);
        assert_eq!(extract_one("", &["".into(), "a".into()]), Some((0, 0.0)));
        assert_eq!(extract_one("ab", &[]), None);
    }
    #[test]
    fn floats_print_like_python() {
        assert_eq!(py_float_repr(py_round4(0.867312)), "0.8673");
        assert_eq!(py_float_repr(1.0), "1.0");
        assert_eq!(py_float_repr(py_round4(-4.00001)), "-4.0");
    }
}
