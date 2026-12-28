//! Version mapping, equivalent to `UseMapping` in Notebook-Flask's
//! `modules/mapping/mapping.py`. Its CSV drives the note transfer.
//!
//! The pages are paired by [`diff::match_pages`], as on the difference page:
//! in order, one to one, and only when their text is alike. The table of
//! contents is not used on purpose. Lines of ordinary tables can look like its
//! entries, which used to send whole chapters to a single page.
//!
//! [`PdfText`] also offers text like `pdfplumber`'s `page.extract_text()`
//! (word and line clustering with 3 pt tolerances) for the document outline.
use crate::{diff, py_unicode};
use mupdf::{Document, Font, Point, Quad, TextCharFlags, TextPageFlags, text_page::{TextBlockType, TextLine, TextChar}};
use std::{collections::{BTreeMap, HashMap}, error::Error, path::Path};

#[derive(Clone, Debug)]
pub struct ExtractedPage {
    pub page: usize,
    /// `re.sub(r'\s+', ' ', page.get_text("text", clip)).strip()`; empty for blank pages.
    pub content: String,
}

/// An opened PDF: body text of every page, plus pdfplumber-style text
/// computed on demand.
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

/// Python `round(x, 4)`.
pub fn py_round4(x: f64) -> f64 { format!("{x:.4}").parse().unwrap_or(x) }

/// Python `repr(float)` for the values written to the mapping CSV.
pub fn py_float_repr(x: f64) -> String { format!("{x:?}") }

// ------------------------------------------------------------ UseMapping

/// `UseMapping` without writing files: page pairs, blank pages and the CSV rows.
pub fn use_mapping(old_path: &Path, new_path: &Path) -> Result<MappingResult, Box<dyn Error>> {
    Ok(mapping_rows(&diff::match_pages(old_path, new_path)?))
}

fn mapping_rows(matching: &diff::Matching) -> MappingResult {
    let (old_total, new_total) = (matching.old_blank.len(), matching.new_blank.len());
    let blanks = |pages: &[bool]| (1..).zip(pages).filter(|(_, blank)| **blank).map(|(page, _)| page).collect::<Vec<i64>>();
    let (old_blanks, new_blanks) = (blanks(&matching.old_blank), blanks(&matching.new_blank));
    let mapping: Vec<(i64, i64)> = matching.pairs.iter().map(|&(old, new, _)| (old as i64 + 1, new as i64 + 1)).collect();
    let (blank_matches, inserts, shifts) = crate::plan_blank_pages(&old_blanks, &new_blanks, &mapping, new_total as i64);
    let shift: HashMap<i64, i64> = shifts.into_iter().collect();
    let content: HashMap<usize, (i64, f64)> = matching.pairs.iter().map(|&(old, new, score)| (old + 1, (new as i64 + 1, py_round4(score)))).collect();
    let blank_match: HashMap<i64, i64> = blank_matches.into_iter().collect();
    let blank_insert: BTreeMap<i64, i64> = inserts.iter().copied().collect();
    let mut positions: Vec<i64> = inserts.iter().map(|(_, after)| *after).collect();
    positions.sort_unstable();
    let mut rows = Vec::with_capacity(old_total);
    let mut inserted_pages = Vec::new();
    for old_page in 1..=old_total {
        let key = old_page as i64;
        if let Some(&(page, similarity)) = content.get(&old_page) {
            let adjusted = shift.get(&page).copied().unwrap_or(page);
            let confidence = if similarity >= 0.8 { "High" } else if similarity >= 0.5 { "Medium" } else { "Low" };
            let note = if confidence == "High" { "" } else { "請核對跨頁內容" };
            rows.push(MappingRow { old_page, new_page: Some(adjusted as usize), similarity, mode: "Global".into(), confidence, note });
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
            rows.push(MappingRow { old_page, new_page: None, similarity: 0.0, mode: MODE_UNMATCHED.into(), confidence: "Low", note: "未可靠配對，請人工確認" });
        }
    }
    MappingResult { old_total, new_total, rows, inserted_pages }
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
    fn rows_cover_paired_blank_and_unmatched_pages() {
        let result = mapping_rows(&diff::Matching {
            pairs: vec![(0, 0, 0.95), (2, 1, 0.61), (4, 3, 1.0)],
            old_blank: vec![false, true, false, false, false],
            new_blank: vec![false; 4],
        });
        let rows: Vec<_> = result.rows.iter().map(|r| (r.old_page, r.new_page, r.mode.as_str(), r.confidence, r.note)).collect();
        assert_eq!(rows, vec![
            (1, Some(1), "Global", "High", ""),
            (2, Some(2), MODE_BLANK_INSERTED, "High", "Blank Page Added"),
            (3, Some(3), "Global", "Medium", "請核對跨頁內容"),
            (4, None, MODE_UNMATCHED, "Low", "未可靠配對，請人工確認"),
            (5, Some(5), "Global", "High", ""),
        ]);
        assert_eq!(result.inserted_pages, vec![2]);
    }
    #[test]
    fn floats_print_like_python() {
        assert_eq!(py_float_repr(py_round4(0.867312)), "0.8673");
        assert_eq!(py_float_repr(1.0), "1.0");
        assert_eq!(py_float_repr(py_round4(-4.00001)), "-4.0");
    }
}
