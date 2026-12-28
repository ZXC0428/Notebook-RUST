//! Note migration: a line-by-line port of Notebook-Flask's
//! `modules/move_annotation/pdf_annotation_migrate.py` (`migrate_all_to_pdf`).
//!
//! Text queries go through [`crate::pymu`] (PyMuPDF semantics) and string
//! scoring through [`crate::pyalgo`] (rapidfuzz / difflib semantics). The
//! annotation dictionaries are edited like the original's pdfrw objects: the
//! annotation object itself is moved and edited, `/P` is re-pointed, and split
//! squares / lines are shallow copies.
//!
//! Two rules go beyond the original, which drops every note of a page without
//! a counterpart and may move a note to any similar text on a nearby page:
//! * notes of unmatched pages are looked up by their text between the pages
//!   that surround them ([`Migrator::find_unmatched`]); those not found keep
//!   their position on the expected page and are listed in [`Summary::unsure`];
//! * a note leaves its mapped page only for the same text
//!   ([`Migrator::same_text`]), so a mark on a changed number keeps its cell.
//!
//! Other differences, none of which moves an annotation:
//! * numbers are written through lopdf's `f32` reals (the original writes
//!   `{:.4f}` text), so they can differ in the fifth decimal;
//! * references to pages of the annotated PDF that pdfrw would copy along as
//!   orphan pages (e.g. a stale `/P`) become `null`;
//! * diff bookmarks are appended to the existing outline instead of PyMuPDF
//!   rewriting the whole outline with `set_toc`.

use crate::pyalgo::{codes3, has_cjk, isalnum, isdigit, median, no_ws, partial_ratio, partial_ratio_chars, plen, ratio, ratio_chars, strip};
use crate::pymu::{PyDoc, R};
use lopdf::{Dictionary, Document, Object, ObjectId};
use std::{cell::RefCell, collections::{HashMap, HashSet}, error::Error, path::Path, rc::Rc};

type Res<T> = Result<T, Box<dyn Error>>;

/// `processed_offsets_map` entry: `(old_rect_f, dx, dy, target_new_idx, is_direct)`.
#[derive(Clone, Copy, Debug)]
struct Entry { rect: R, dx: f64, dy: f64, target: usize, direct: bool }

/// `find_text_based_position` result: quads, new PDF rect, old PDF rect.
#[derive(Clone, Debug)]
struct TextResult { quads: Vec<f64>, rect: [f64; 4], old_rect: [f64; 4] }

/// Where a note of an unmatched page belongs: at its text, or moved along with
/// the texts around it.
enum Found { Text(TextResult), Nearby(f64, f64) }

/// `find_precise_offset` result.
#[derive(Clone, Copy, Debug)]
struct Offset { dx: f64, dy: f64, target: Option<usize>, status: &'static str, count: i64 }

const GROUP: &str = "群組";
const PRECISE: &str = "精準AI";
const WEAK: &str = "弱AI";
const MARKUP: [&[u8]; 4] = [b"Highlight", b"Underline", b"StrikeOut", b"Squiggly"];

fn is_markup(s: &[u8]) -> bool { MARKUP.contains(&s) }

/// Migration counts, for the web worker's report.
#[derive(Clone, Debug, Default)]
pub struct Summary { pub copied: usize, pub relocated: usize, pub unsure: Vec<Unsure> }

/// A note whose text is not in the new PDF: its one-based old page and the new
/// page it was put on, its subtype, and its own text or else the text it marks.
#[derive(Clone, Debug, serde::Serialize)]
pub struct Unsure { pub page: usize, pub new_page: usize, pub kind: String, pub text: String }

// ------------------------------------------------------------------ sections

fn section_regex() -> &'static regex::Regex {
    static RE: std::sync::OnceLock<regex::Regex> = std::sync::OnceLock::new();
    RE.get_or_init(|| regex::Regex::new(r"^C\d+.*C\d+").unwrap())
}

/// `get_pdf_sections(doc)`.
fn get_pdf_sections(doc: &PyDoc) -> Vec<Option<String>> {
    let re = section_regex();
    let mut sections = Vec::new();
    let mut current: Option<String> = None;
    for i in 0..doc.len() {
        let lines: Vec<&str> = doc.text(i).split('\n').map(strip).filter(|l| !l.is_empty()).collect();
        let is_app_b = lines.iter().take(3).any(|l| l.contains("附錄B") || l.contains("Appendix B"));
        if is_app_b {
            let mut organ: Option<String> = None;
            for w in lines.windows(3) {
                let (l1, l2, l3) = (w[0], w[1], w[2]);
                if isdigit(l1) && re.is_match(l3) { organ = Some(l2.to_owned()); break; }
                if re.is_match(l2) && !isdigit(l1) && !l1.contains("附錄B") { organ = Some(l1.to_owned()); break; }
            }
            if let Some(o) = organ { current = Some(o); }
        } else {
            current = None;
        }
        sections.push(current.clone());
    }
    sections
}

fn sections_match(a: &Option<String>, b: &Option<String>) -> bool { crate::sections_match(a.as_deref(), b.as_deref()) }

// ------------------------------------------------------------------ PDF helpers

fn resolve<'a>(doc: &'a Document, obj: &'a Object) -> &'a Object {
    doc.dereference(obj).map(|(_, o)| o).unwrap_or(obj)
}

fn dict_get<'a>(doc: &'a Document, dict: &'a Dictionary, key: &[u8]) -> Option<&'a Object> {
    dict.get(key).ok().map(|o| resolve(doc, o))
}

fn num(doc: &Document, o: &Object) -> Option<f64> {
    match resolve(doc, o) { Object::Integer(i) => Some(*i as f64), Object::Real(r) => Some(*r as f64), _ => None }
}

/// Python truthiness of `annot.get(key)`.
fn truthy(doc: &Document, dict: &Dictionary, key: &[u8]) -> bool {
    match dict_get(doc, dict, key) {
        None | Some(Object::Null) => false,
        Some(Object::Array(a)) => !a.is_empty(),
        Some(Object::Dictionary(d)) => !d.is_empty(),
        Some(Object::Boolean(b)) => *b,
        Some(Object::Integer(i)) => *i != 0,
        Some(Object::Real(r)) => *r != 0.0,
        Some(Object::String(s, _)) => !s.is_empty(),
        Some(_) => true,
    }
}

fn num_array(doc: &Document, dict: &Dictionary, key: &[u8]) -> Option<Vec<f64>> {
    let a = dict_get(doc, dict, key)?.as_array().ok()?;
    if a.is_empty() { return None; }
    Some(a.iter().map(|v| num(doc, v)).collect::<Option<Vec<_>>>().unwrap_or_default())
}

/// `pdfrw.PdfObject(f"{x:.4f}")`.
fn fmt4(x: f64) -> Object { Object::Real(format!("{x:.4}").parse::<f32>().unwrap_or(x as f32)) }
fn arr4(v: &[f64]) -> Object { Object::Array(v.iter().map(|x| fmt4(*x)).collect()) }

/// Visible page box (CropBox ∩ MediaBox) of a page, inherited through /Parent.
fn page_box(doc: &Document, page: ObjectId) -> [f64; 4] {
    let get = |key: &[u8]| -> Option<[f64; 4]> {
        let mut id = page;
        for _ in 0..32 {
            let d = doc.get_object(id).ok()?.as_dict().ok()?;
            if let Some(a) = dict_get(doc, d, key).and_then(|o| o.as_array().ok()) {
                let v: Vec<f64> = a.iter().filter_map(|x| num(doc, x)).collect();
                if v.len() == 4 { return Some([v[0].min(v[2]), v[1].min(v[3]), v[0].max(v[2]), v[1].max(v[3])]); }
            }
            id = d.get(b"Parent").ok()?.as_reference().ok()?;
        }
        None
    };
    let media = get(b"MediaBox").unwrap_or([0.0, 0.0, 612.0, 792.0]);
    match get(b"CropBox") {
        Some(c) => [c[0].max(media[0]), c[1].max(media[1]), c[2].min(media[2]), c[3].min(media[3])],
        None => media,
    }
}

/// The annotation objects of a page, in `/Annots` order (direct dictionaries
/// are given an object id so they can be edited and moved like the others).
fn page_annots(doc: &mut Document, page: ObjectId) -> Vec<ObjectId> {
    let Some(annots) = doc.get_object(page).ok().and_then(|o| o.as_dict().ok()).and_then(|d| d.get(b"Annots").ok()).cloned() else { return Vec::new() };
    let items = match resolve(doc, &annots) { Object::Array(a) => a.clone(), _ => return Vec::new() };
    let mut ids = Vec::new();
    for item in items {
        match item {
            Object::Reference(id) => if doc.get_object(id).is_ok_and(|o| o.as_dict().is_ok()) { ids.push(id) },
            Object::Dictionary(d) => ids.push(doc.add_object(d)),
            _ => {}
        }
    }
    ids
}

/// `[annot.rect for annot in page.annots() if annot.type[1] == 'FreeText']`.
fn freetext_rects(doc: &Document, page: ObjectId) -> Vec<R> {
    let b = page_box(doc, page);
    let Some(annots) = doc.get_object(page).ok().and_then(|o| o.as_dict().ok()).and_then(|d| dict_get(doc, d, b"Annots")).and_then(|o| o.as_array().ok()) else { return Vec::new() };
    let mut out = Vec::new();
    for item in annots {
        let Ok(d) = resolve(doc, item).as_dict() else { continue };
        if dict_get(doc, d, b"Subtype").and_then(|o| o.as_name().ok()) != Some(b"FreeText") { continue; }
        let Some(r) = num_array(doc, d, b"Rect").filter(|r| r.len() == 4) else { continue };
        let (x0, x1) = (r[0].min(r[2]) as f32, r[0].max(r[2]) as f32);
        let (y0, y1) = (r[1].min(r[3]) as f32, r[1].max(r[3]) as f32);
        let (bx, by) = (b[0] as f32, b[3] as f32);
        out.push(R::new((x0 - bx) as f64, (by - y1) as f64, (x1 - bx) as f64, (by - y0) as f64));
    }
    out
}

// ------------------------------------------------------------------ migrator

struct Migrator<'a> {
    old: &'a PyDoc,
    new: &'a PyDoc,
    old_sections: Vec<Option<String>>,
    new_sections: Vec<Option<String>>,
    old_ft: Vec<Vec<R>>,
    new_ft: Vec<Vec<R>>,
    anchors: RefCell<HashMap<(bool, usize), Rc<Vec<(R, String)>>>>,
    compact: RefCell<HashMap<usize, Rc<Vec<char>>>>,
    norm: RefCell<HashMap<(bool, usize), Rc<(Vec<char>, Vec<usize>)>>>,
    blocks: RefCell<HashMap<(usize, usize), Rc<Vec<(usize, usize, usize)>>>>,
}

/// A page of either document.
#[derive(Clone, Copy)]
struct Pg<'a> { doc: &'a PyDoc, i: usize, is_old: bool }

impl<'a> Pg<'a> {
    fn rect(&self) -> R { self.doc.rect(self.i) }
}

fn get_word_score(w: &(R, String), center: (f64, f64), annot_rect: &R) -> f64 {
    let r = w.0;
    let dx = (r.x0 + r.x1) / 2.0 - center.0;
    let dy = (r.y0 + r.y1) / 2.0 - center.1;
    let mut dist = (dx * dx + (dy * 5.0) * (dy * 5.0)).sqrt();
    if annot_rect.intersects(&r) { dist *= 0.3; }
    let text = strip(&w.1);
    if plen(text) < 2 { dist += 1000.0; }
    if isdigit(text) { dist += 200.0; }
    dist
}

/// The rectangles of `/QuadPoints` on a page of the given height.
fn quad_rects(points: &[f64], height: f64) -> Vec<R> {
    points.chunks_exact(8).map(|q| {
        let min = |i: usize| q.iter().skip(i).step_by(2).copied().fold(f64::INFINITY, f64::min);
        let max = |i: usize| q.iter().skip(i).step_by(2).copied().fold(f64::NEG_INFINITY, f64::max);
        R::new(min(0), height - max(1), max(0), height - min(1))
    }).collect()
}

fn covered_by(r: &R, c: &R) -> bool { r.intersects(c) && r.and(c).area() / c.area().max(1.0) > 0.3 }

/// How alike a marked text and the text found for it are (0-100), and whether
/// that is enough to move the mark to another page. Numbers and short words
/// turn up everywhere, so they must be equal and `context` must agree too.
fn text_agrees(source: &[char], found: &[char], context: impl FnOnce() -> f64) -> Option<f64> {
    if source.iter().filter(|c| c.is_alphabetic()).count() >= 6 {
        return Some(ratio_chars(source, found)).filter(|score| *score >= 80.0);
    }
    (!source.is_empty() && source == found && context() >= 60.0).then_some(100.0)
}

/// `min(items, key=...)`: the first minimum.
fn first_min<T: Copy>(items: impl IntoIterator<Item = T>, key: impl Fn(&T) -> f64) -> Option<T> {
    let mut best: Option<(T, f64)> = None;
    for it in items { let k = key(&it); if best.as_ref().is_none_or(|(_, b)| k < *b) { best = Some((it, k)); } }
    best.map(|(t, _)| t)
}

impl<'a> Migrator<'a> {
    fn old_pg(&self, i: usize) -> Pg<'a> { Pg { doc: self.old, i, is_old: true } }
    fn new_pg(&self, i: usize) -> Pg<'a> { Pg { doc: self.new, i, is_old: false } }

    /// Span-based anchor words of `find_precise_offset.get_words`.
    fn anchor_words(&self, p: Pg) -> Rc<Vec<(R, String)>> {
        if let Some(v) = self.anchors.borrow().get(&(p.is_old, p.i)) { return v.clone(); }
        let mut spans = Vec::new();
        for span in p.doc.spans(p.i) {
            let t = strip(&span.text);
            let b = span.bbox;
            if has_cjk(t) {
                let clean = no_ws(t);
                if plen(&clean) >= 3 { spans.push((b, clean)); }
            } else {
                let tc: Vec<char> = t.chars().collect();
                let l = tc.len();
                let width = b.x1 - b.x0;
                let mut idx = 0usize;
                for w in t.split(|c: char| crate::py_unicode::is_space(c)).filter(|w| !w.is_empty()) {
                    let wc: Vec<char> = w.chars().collect();
                    let start = (idx..=l.saturating_sub(wc.len())).find(|&s| tc[s..].starts_with(&wc)).unwrap_or(idx);
                    let end = start + wc.len();
                    idx = end;
                    let x0 = if l > 0 { b.x0 + (start as f64 / l as f64) * width } else { b.x0 };
                    let x1 = if l > 0 { b.x0 + (end as f64 / l as f64) * width } else { b.x1 };
                    if wc.len() >= 3 { spans.push((R::new(x0, b.y0, x1, b.y1), w.to_owned())); }
                }
            }
        }
        let rc = Rc::new(spans);
        self.anchors.borrow_mut().insert((p.is_old, p.i), rc.clone());
        rc
    }

    fn freetext(&self, p: Pg) -> &[R] { if p.is_old { &self.old_ft[p.i] } else { &self.new_ft[p.i] } }

    fn find_precise_offset(&self, old: Pg, new: Pg, old_rect: R, processed: &[Entry], allow_group: bool, prefer_context: bool) -> Offset {
        if allow_group {
            for e in processed {
                if !e.direct { continue; }
                if (old_rect.x0 - e.rect.x0).abs() < 50.0 && (old_rect.y0 - e.rect.y0).abs() < 120.0 {
                    return Offset { dx: e.dx, dy: e.dy, target: Some(e.target), status: GROUP, count: 999 };
                }
            }
        }
        let filter_ft = |words: &[(R, String)], ft: &[R]| -> Vec<(R, String)> {
            if ft.is_empty() { return words.to_vec(); }
            words.iter().filter(|w| !ft.iter().any(|r| w.0.intersects(r) && w.0.and(r).area() / w.0.area() > 0.5)).cloned().collect()
        };
        let words_old = self.anchor_words(old);
        if words_old.is_empty() { return Offset { dx: 0.0, dy: 0.0, target: None, status: "無舊文保底", count: 0 }; }
        let words_new = self.anchor_words(new);
        if words_new.is_empty() { return Offset { dx: 0.0, dy: 0.0, target: None, status: "無新文保底", count: 0 }; }
        let words_old = filter_ft(&words_old, self.freetext(old));
        let words_new = filter_ft(&words_new, self.freetext(new));

        let center = ((old_rect.x0 + old_rect.x1) / 2.0, (old_rect.y0 + old_rect.y1) / 2.0);
        let mut sorted: Vec<(f64, &(R, String))> = words_old.iter().map(|w| (get_word_score(w, center, &old_rect), w)).collect();
        sorted.sort_by(|a, b| a.0.partial_cmp(&b.0).unwrap());
        let new_rect = new.rect();
        let new_texts: Vec<&str> = words_new.iter().map(|w| strip(&w.1)).collect();
        let clean_new: Vec<Vec<char>> = new_texts.iter().map(|t| no_ws(t).chars().collect()).collect();
        let (mut offsets_x, mut offsets_y) = (Vec::new(), Vec::new());
        let mut context: Vec<(f64, f64, usize)> = Vec::new();
        for (anchor_index, (_, cw)) in sorted.iter().take(12).enumerate() {
            let text = strip(&cw.1);
            if plen(text) < 3 { continue; }
            let cw_old = cw.0;
            let mut hits = new.doc.search_for(new.i, text);
            if hits.is_empty() || hits.len() > 3 {
                let clean: Vec<char> = no_ws(text).chars().collect();
                let text_alnum = clean.iter().filter(|c| isalnum(**c)).count();
                let mut matches: Vec<(f64, usize)> = Vec::new();
                for (i, nt) in clean_new.iter().enumerate() {
                    let score = partial_ratio_chars(&clean, nt);
                    if score >= 95.0 {
                        let nt_alnum = nt.iter().filter(|c| isalnum(**c)).count();
                        if nt_alnum < text_alnum && (nt_alnum as f64 / text_alnum as f64) < 0.5 { continue; }
                        matches.push((score, i));
                    }
                }
                matches.sort_by(|a, b| b.0.partial_cmp(&a.0).unwrap());
                for (_, idx) in matches.into_iter().take(3) {
                    let nw = words_new[idx].0;
                    if (nw.y0 - cw_old.y0).abs() < new_rect.height() * 0.9 { hits.push(nw); }
                }
            }
            if !hits.is_empty() {
                let valid: Vec<(f64, f64)> = hits.iter().map(|h| (h.x0 - cw_old.x0, h.y0 - cw_old.y0))
                    .filter(|(dx, dy)| dx.abs() < new_rect.width() * 0.4 && dy.abs() < new_rect.height() * 0.9).collect();
                if prefer_context {
                    context.extend(valid.iter().map(|(dx, dy)| (*dx, *dy, anchor_index)));
                } else if let Some((dx, dy)) = first_min(valid.iter().copied(), |v| v.1.abs() + v.0.abs()) {
                    offsets_x.push(dx);
                    offsets_y.push(dy);
                }
            }
        }
        if prefer_context && !context.is_empty() {
            let unique = |c: &[(f64, f64, usize)]| c.iter().map(|x| x.2).collect::<HashSet<_>>().len();
            let mut best: Vec<(f64, f64, usize)> = Vec::new();
            for &(dx0, dy0, _) in &context {
                let cluster: Vec<_> = context.iter().copied().filter(|x| (x.0 - dx0).abs() < 18.0 && (x.1 - dy0).abs() < 18.0).collect();
                let (cu, bu) = (unique(&cluster), unique(&best));
                if cu > bu {
                    best = cluster;
                } else if cu == bu && cu > 0 {
                    let mc = median(cluster.iter().map(|x| x.0).collect()).abs() + median(cluster.iter().map(|x| x.1).collect()).abs();
                    let mb = median(best.iter().map(|x| x.0).collect()).abs() + median(best.iter().map(|x| x.1).collect()).abs();
                    if mc < mb { best = cluster; }
                }
            }
            let count = unique(&best);
            if count > 0 {
                return Offset { dx: median(best.iter().map(|x| x.0).collect()), dy: median(best.iter().map(|x| x.1).collect()),
                    target: None, status: if count >= 2 { PRECISE } else { WEAK }, count: count as i64 };
            }
        }
        if offsets_x.len() >= 2 {
            let (mx, my) = (median(offsets_x.clone()), median(offsets_y.clone()));
            let pairs: Vec<(f64, f64)> = offsets_x.iter().zip(&offsets_y).map(|(a, b)| (*a, *b)).filter(|(a, b)| (a - mx).abs() < 15.0 && (b - my).abs() < 15.0).collect();
            if pairs.len() >= 2 {
                return Offset { dx: median(pairs.iter().map(|p| p.0).collect()), dy: median(pairs.iter().map(|p| p.1).collect()), target: None, status: PRECISE, count: pairs.len() as i64 };
            } else if pairs.len() == 1 {
                return Offset { dx: pairs[0].0, dy: pairs[0].1, target: None, status: WEAK, count: 1 };
            }
        } else if offsets_x.len() == 1 {
            return Offset { dx: offsets_x[0], dy: offsets_y[0], target: None, status: WEAK, count: 1 };
        }
        Offset { dx: 0.0, dy: 0.0, target: None, status: "兜底零位移", count: 0 }
    }

    /// `get_page_chars`: rawdict chars, stripped, as (rect, char).
    fn chars(p: Pg) -> Vec<(R, char)> {
        p.doc.raw_chars(p.i).iter().filter(|c| !crate::py_unicode::is_space(c.c)).map(|c| (c.bbox, c.c)).collect()
    }

    fn local_context(p: Pg, rect: &R, radius: usize) -> String {
        let words = p.doc.words_sorted(p.i);
        let touched: Vec<usize> = words.iter().enumerate().filter(|(_, w)| rect.intersects(&w.r)).map(|(i, _)| i).collect();
        if touched.is_empty() { return String::new(); }
        let start = touched[0].saturating_sub(radius);
        let end = (touched[touched.len() - 1] + radius + 1).min(words.len());
        words[start..end].iter().map(|w| no_ws(&w.text)).collect()
    }

    fn row_context(p: Pg, rect: &R) -> String {
        let pad = (rect.height() * 0.35).max(10.0);
        let mut row: Vec<&crate::pymu::Word> = p.doc.words(p.i).iter().filter(|w| w.r.y1 >= rect.y0 - pad && w.r.y0 <= rect.y1 + pad).collect();
        row.sort_by(|a, b| (a.r.y0 / 8.0).round_ties_even().partial_cmp(&(b.r.y0 / 8.0).round_ties_even()).unwrap().then(a.r.x0.partial_cmp(&b.r.x0).unwrap()));
        row.iter().map(|w| no_ws(&w.text)).collect()
    }

    fn hit_context_score(new: Pg, source_local: &str, source_row: &str, hit: &R) -> f64 {
        let target_local = Self::local_context(new, hit, 16);
        let target_row = Self::row_context(new, hit);
        ratio(source_row, &target_row) * 0.7 + ratio(source_local, &target_local) * 0.2 + partial_ratio(source_local, &target_local) * 0.1
    }

    fn normalized(&self, p: Pg, chars: &[(R, char)]) -> Rc<(Vec<char>, Vec<usize>)> {
        if let Some(v) = self.norm.borrow().get(&(p.is_old, p.i)) { return v.clone(); }
        let mut s = Vec::new();
        let mut map = Vec::new();
        for (idx, (_, c)) in chars.iter().enumerate() {
            if matches!(c, '\u{f09f}' | '\u{2022}' | '\u{ad}' | '\u{200b}') { continue; }
            let Some(n) = crate::pyalgo::nfkc_lower_first(*c) else { continue };
            let n = match n { '（' => '(', '）' => ')', '：' => ':', '；' => ';', '，' => ',', '。' => '.', '、' => ',', o => o };
            s.push(n);
            map.push(idx);
        }
        let rc = Rc::new((s, map));
        self.norm.borrow_mut().insert((p.is_old, p.i), rc.clone());
        rc
    }

    fn find_text_based_position(&self, old: Pg, new: Pg, old_rect_f: R, quadpoints: Option<&[f64]>) -> Option<TextResult> {
        let old_chars = Self::chars(old);
        let old_h = old.rect().height();
        let quad_rects = quad_rects(quadpoints.unwrap_or(&[]), old_h);
        let covered: Vec<usize> = old_chars.iter().enumerate().filter(|(_, (c, _))| {
            if !quad_rects.is_empty() { quad_rects.iter().any(|q| covered_by(q, c)) } else { covered_by(&old_rect_f, c) }
        }).map(|(i, _)| i).collect();
        if covered.is_empty() { return None; }

        let new_h = new.rect().height();
        let new_chars = Self::chars(new);
        let result_from_direct_hit = |hit: &R, exact: Option<&[(R, char)]>| -> TextResult {
            let oc: Vec<&R> = covered.iter().map(|&i| &old_chars[i].0).collect();
            let old_rect = R::new(oc.iter().map(|r| r.x0).fold(f64::INFINITY, f64::min), oc.iter().map(|r| r.y0).fold(f64::INFINITY, f64::min),
                                  oc.iter().map(|r| r.x1).fold(f64::NEG_INFINITY, f64::max), oc.iter().map(|r| r.y1).fold(f64::NEG_INFINITY, f64::max));
            let mut matched: Vec<R> = match exact {
                Some(e) => e.iter().map(|c| c.0).collect(),
                None => new_chars.iter().filter(|(c, _)| covered_by(hit, c)).map(|c| c.0).collect(),
            };
            let mut fragments: Vec<Vec<R>> = Vec::new();
            if !matched.is_empty() {
                matched.sort_by(|a, b| a.y0.partial_cmp(&b.y0).unwrap().then(a.x0.partial_cmp(&b.x0).unwrap()));
                let mut current = vec![matched[0]];
                for c in &matched[1..] {
                    let prev = *current.last().unwrap();
                    let same_line = (c.y0 - prev.y0).abs() <= 6.0;
                    let close = c.x0 - prev.x1 <= (prev.y1 - prev.y0).max(12.0);
                    if same_line && close { current.push(*c); } else { fragments.push(std::mem::replace(&mut current, vec![*c])); }
                }
                fragments.push(current);
            } else {
                fragments.push(vec![*hit]);
            }
            let rects: Vec<R> = fragments.iter().map(|f| R::new(f.iter().map(|r| r.x0).fold(f64::INFINITY, f64::min), f.iter().map(|r| r.y0).fold(f64::INFINITY, f64::min),
                f.iter().map(|r| r.x1).fold(f64::NEG_INFINITY, f64::max), f.iter().map(|r| r.y1).fold(f64::NEG_INFINITY, f64::max))).collect();
            let mut quads = Vec::new();
            for r in &rects { quads.extend([r.x0, new_h - r.y0, r.x1, new_h - r.y0, r.x0, new_h - r.y1, r.x1, new_h - r.y1]); }
            let mut u = rects[0];
            for r in &rects[1..] { u = u.or(r); }
            TextResult { quads, rect: [u.x0, new_h - u.y1, u.x1, new_h - u.y0], old_rect: [old_rect.x0, old_h - old_rect.y1, old_rect.x1, old_h - old_rect.y0] }
        };
        let rect_of = |cs: &[(R, char)]| R::new(cs.iter().map(|c| c.0.x0).fold(f64::INFINITY, f64::min), cs.iter().map(|c| c.0.y0).fold(f64::INFINITY, f64::min),
            cs.iter().map(|c| c.0.x1).fold(f64::NEG_INFINITY, f64::max), cs.iter().map(|c| c.0.y1).fold(f64::NEG_INFINITY, f64::max));
        let old_w = old.rect().width().max(1.0);
        let old_hh = old.rect().height().max(1.0);
        let new_w = new.rect().width().max(1.0);
        let new_hh = new.rect().height().max(1.0);
        let source_x = (old_rect_f.x0 + old_rect_f.x1) / 2.0 / old_w;
        let source_y = (old_rect_f.y0 + old_rect_f.y1) / 2.0 / old_hh;

        let compact_covered: Vec<char> = covered.iter().map(|&i| old_chars[i].1).collect();
        let compact_new: Vec<char> = new_chars.iter().map(|c| c.1).collect();
        let mut direct: Vec<(R, usize)> = Vec::new();
        if compact_covered.len() >= 2 && !compact_new.is_empty() {
            let n = compact_covered.len();
            let mut start = 0;
            while start + n <= compact_new.len() {
                match (start..=compact_new.len() - n).find(|&s| compact_new[s..s + n] == compact_covered[..]) {
                    Some(at) => { direct.push((rect_of(&new_chars[at..at + n]), at)); start = at + 1; }
                    None => break,
                }
            }
        }
        let n = compact_covered.len();
        if direct.len() == 1 {
            let (hit, at) = direct[0];
            return Some(result_from_direct_hit(&hit, Some(&new_chars[at..at + n])));
        }
        if direct.len() > 1 {
            let src_ctx = Self::local_context(old, &old_rect_f, 16);
            let src_row = Self::row_context(old, &old_rect_f);
            let mut scored: Vec<(f64, f64, R, usize)> = direct.iter().map(|(hit, at)| {
                let cs = Self::hit_context_score(new, &src_ctx, &src_row, hit);
                let hx = (hit.x0 + hit.x1) / 2.0 / new_w;
                let hy = (hit.y0 + hit.y1) / 2.0 / new_hh;
                (cs - 45.0 * (hy - source_y).abs() - 12.0 * (hx - source_x).abs(), cs, *hit, *at)
            }).collect();
            scored.sort_by(|a, b| b.0.partial_cmp(&a.0).unwrap());
            if scored[0].1 >= 60.0 {
                let (_, _, hit, at) = scored[0];
                return Some(result_from_direct_hit(&hit, Some(&new_chars[at..at + n])));
            }
        }

        let mut covered_text = strip(&old.doc.text_clip(old.i, old_rect_f)).to_owned();
        if covered_text.is_empty() { covered_text = compact_covered.iter().collect(); }
        let mut direct_hits: Vec<R> = Vec::new();
        if plen(&no_ws(&covered_text)) >= 2 {
            let mut hits = new.doc.search_for(new.i, &covered_text);
            hits.sort_by(|a, b| a.y0.partial_cmp(&b.y0).unwrap().then(a.x0.partial_cmp(&b.x0).unwrap()));
            for hit in hits {
                if let Some(prev) = direct_hits.last_mut() {
                    let same_line = (hit.y0 - prev.y0).abs() <= 8.0 && (hit.y1 - prev.y1).abs() <= 8.0;
                    if same_line && hit.x0 <= prev.x1 + 30.0 { *prev = prev.or(&hit); continue; }
                }
                direct_hits.push(hit);
            }
        }
        if direct_hits.len() == 1 { return Some(result_from_direct_hit(&direct_hits[0], None)); }
        if direct_hits.len() > 1 {
            let src_ctx = Self::local_context(old, &old_rect_f, 16);
            let src_row = Self::row_context(old, &old_rect_f);
            let mut scored: Vec<(f64, f64, R)> = direct_hits.iter().map(|hit| {
                let cs = Self::hit_context_score(new, &src_ctx, &src_row, hit);
                let hx = (hit.x0 + hit.x1) / 2.0 / new_w;
                let hy = (hit.y0 + hit.y1) / 2.0 / new_hh;
                let penalty = 45.0 * (hy - source_y).abs() + 12.0 * (hx - source_x).abs();
                (cs - penalty, cs, *hit)
            }).collect();
            scored.sort_by(|a, b| b.0.partial_cmp(&a.0).unwrap());
            if scored[0].1 >= 60.0 { return Some(result_from_direct_hit(&scored[0].2, None)); }
        }

        let normalized_covered: Vec<char> = no_ws(&covered_text).chars().collect();
        let ln = normalized_covered.len();
        if direct_hits.is_empty() && (4..=12).contains(&ln) {
            let src_ctx = Self::local_context(old, &old_rect_f, 16);
            let src_row = Self::row_context(old, &old_rect_f);
            let mut fragment_hits: Vec<(f64, usize, R)> = Vec::new();
            let mut seen: HashSet<String> = HashSet::new();
            let minimum = 2.max(ln - 3);
            for length in (minimum..ln).rev() {
                for start in 0..=ln - length {
                    let fragment: String = normalized_covered[start..start + length].iter().collect();
                    if !seen.insert(fragment.clone()) { continue; }
                    for hit in new.doc.search_for(new.i, &fragment) {
                        fragment_hits.push((Self::hit_context_score(new, &src_ctx, &src_row, &hit), length, hit));
                    }
                }
            }
            if !fragment_hits.is_empty() {
                fragment_hits.sort_by(|a, b| b.0.partial_cmp(&a.0).unwrap().then(b.1.cmp(&a.1)));
                if fragment_hits[0].0 >= 65.0 { return Some(result_from_direct_hit(&fragment_hits[0].2, None)); }
            }
        }

        if new_chars.is_empty() { return None; }
        let old_norm = self.normalized(old, &old_chars);
        let new_norm = self.normalized(new, &new_chars);
        let (old_s, old_map) = (&old_norm.0, &old_norm.1);
        let (new_s, new_map) = (&new_norm.0, &new_norm.1);
        let covered_set: HashSet<usize> = covered.iter().copied().collect();
        let covered_norm: Vec<usize> = old_map.iter().enumerate().filter(|(_, x)| covered_set.contains(x)).map(|(i, _)| i).collect();
        let mut mapped: Vec<usize> = Vec::new();
        if !covered_norm.is_empty() {
            let ws = covered_norm[0].saturating_sub(24);
            let we = (covered_norm[covered_norm.len() - 1] + 25).min(old_s.len());
            let context = &old_s[ws..we];
            if context.len() >= 8 {
                let mut occ = Vec::new();
                let mut s = 0;
                while s + context.len() <= new_s.len() {
                    match (s..=new_s.len() - context.len()).find(|&k| new_s[k..k + context.len()] == *context) {
                        Some(at) => { occ.push(at); s = at + 1; if occ.len() > 1 { break; } }
                        None => break,
                    }
                }
                if occ.len() == 1 { mapped = covered_norm.iter().map(|i| occ[0] + (i - ws)).collect(); }
            }
        }
        if mapped.is_empty() {
            let blocks = self.blocks_for(old.i, new.i, old_s, new_s);
            for &x in &covered_norm {
                if let Some(&(a, b, _)) = blocks.iter().find(|&&(a, _, size)| a <= x && x < a + size) { mapped.push(b + (x - a)); }
            }
        }
        if mapped.is_empty() { return None; }
        let mut matched: Vec<(R, char)> = mapped.iter().map(|&x| new_chars[new_map[x]]).collect();
        matched.sort_by(|a, b| a.0.y0.partial_cmp(&b.0.y0).unwrap().then(a.0.x0.partial_cmp(&b.0.x0).unwrap()));
        if (mapped.len() as f64) / (covered_norm.len().max(1) as f64) < 0.60 { return None; }
        if covered_norm.len() < 6 {
            let ync = (matched.iter().map(|c| c.0.y0).fold(f64::INFINITY, f64::min) + matched.iter().map(|c| c.0.y1).fold(f64::NEG_INFINITY, f64::max)) / 2.0;
            let oc: Vec<&R> = covered.iter().map(|&i| &old_chars[i].0).collect();
            let yoc = (oc.iter().map(|r| r.y0).fold(f64::INFINITY, f64::min) + oc.iter().map(|r| r.y1).fold(f64::NEG_INFINITY, f64::max)) / 2.0;
            if (ync - yoc).abs() > 150.0 { return None; }
        }
        let english: Vec<R> = new.doc.words(new.i).iter().filter(|w| !has_cjk(&w.text)).map(|w| w.r).collect();
        let expanded: Vec<R> = matched.iter().map(|(c, _)| {
            match english.iter().find(|w| c.intersects(w) && c.and(w).area() / c.area().max(1.0) > 0.5) {
                Some(w) => R::new(c.x0.min(w.x0), c.y0, c.x1.max(w.x1), c.y1),
                None => *c,
            }
        }).collect();
        let mut lines: Vec<Vec<R>> = Vec::new();
        let mut current = vec![expanded[0]];
        for w in &expanded[1..] {
            if (w.y0 - current.last().unwrap().y0).abs() < 10.0 { current.push(*w); } else { lines.push(std::mem::replace(&mut current, vec![*w])); }
        }
        lines.push(current);
        let mut quads = Vec::new();
        let mut all = Vec::new();
        for l in &lines {
            let r = R::new(l.iter().map(|r| r.x0).fold(f64::INFINITY, f64::min), l.iter().map(|r| r.y0).fold(f64::INFINITY, f64::min),
                           l.iter().map(|r| r.x1).fold(f64::NEG_INFINITY, f64::max), l.iter().map(|r| r.y1).fold(f64::NEG_INFINITY, f64::max));
            quads.extend([r.x0, new_h - r.y0, r.x1, new_h - r.y0, r.x0, new_h - r.y1, r.x1, new_h - r.y1]);
            all.push(r);
        }
        let mut u = all[0];
        for r in &all[1..] { u = u.or(r); }
        let oc: Vec<&R> = covered.iter().map(|&i| &old_chars[i].0).collect();
        let (x0o, y0o) = (oc.iter().map(|r| r.x0).fold(f64::INFINITY, f64::min), oc.iter().map(|r| r.y0).fold(f64::INFINITY, f64::min));
        let (x1o, y1o) = (oc.iter().map(|r| r.x1).fold(f64::NEG_INFINITY, f64::max), oc.iter().map(|r| r.y1).fold(f64::NEG_INFINITY, f64::max));
        Some(TextResult { quads, rect: [u.x0, new_h - u.y1, u.x1, new_h - u.y0], old_rect: [x0o, old_h - y1o, x1o, old_h - y0o] })
    }

    fn blocks_for(&self, oi: usize, ni: usize, a: &[char], b: &[char]) -> Rc<Vec<(usize, usize, usize)>> {
        if let Some(v) = self.blocks.borrow().get(&(oi, ni)) { return v.clone(); }
        let rc = Rc::new(crate::pyalgo::matching_blocks(a, b));
        self.blocks.borrow_mut().insert((oi, ni), rc.clone());
        rc
    }

    fn compact_text(&self, i: usize) -> Rc<Vec<char>> {
        if let Some(v) = self.compact.borrow().get(&i) { return v.clone(); }
        let rc = Rc::new(no_ws(self.new.text(i)).chars().collect::<Vec<char>>());
        self.compact.borrow_mut().insert(i, rc.clone());
        rc
    }

    fn annotation_context(p: Pg, rect: &R, radius: usize) -> String {
        let words = p.doc.words_sorted(p.i);
        if words.is_empty() { return String::new(); }
        let mut touched: Vec<usize> = words.iter().enumerate().filter(|(_, w)| rect.intersects(&w.r)).map(|(i, _)| i).collect();
        if touched.is_empty() {
            let c = ((rect.x0 + rect.x1) / 2.0, (rect.y0 + rect.y1) / 2.0);
            let i = first_min(0..words.len(), |&i| {
                let w = &words[i].r;
                ((w.x0 + w.x1) / 2.0 - c.0).powi(2) + ((w.y0 + w.y1) / 2.0 - c.1).powi(2)
            }).unwrap();
            touched.push(i);
        }
        let start = touched[0].saturating_sub(radius);
        let end = (touched[touched.len() - 1] + radius + 1).min(words.len());
        words[start..end].iter().map(|w| no_ws(&w.text)).collect()
    }

    fn context_score(&self, old: Pg, old_rect: &R, new_i: usize) -> f64 {
        let context = Self::annotation_context(old, old_rect, 4);
        if plen(&context) < 6 { return 0.0; }
        let candidate = self.compact_text(new_i);
        let ctx: Vec<char> = context.chars().collect();
        let mut occurrences = 0;
        let mut s = 0;
        while s + ctx.len() <= candidate.len() {
            match (s..=candidate.len() - ctx.len()).find(|&k| candidate[k..k + ctx.len()] == ctx[..]) {
                Some(at) => { occurrences += 1; s = at + ctx.len(); if occurrences > 1 { break; } }
                None => break,
            }
        }
        if occurrences == 1 { return 1000.0 + ctx.len() as f64; }
        partial_ratio_chars(&ctx, &candidate)
    }

    /// Letters and digits under a mark, whatever their width and case.
    fn marked_text(p: Pg, rects: &[R]) -> Vec<char> {
        Self::chars(p).iter().filter(|(r, _)| rects.iter().any(|q| covered_by(q, r)))
            .filter_map(|(_, c)| crate::pyalgo::nfkc_lower_first(*c)).filter(|c| isalnum(*c)).collect()
    }

    /// The likeness of the marked text and the text `found` on another page,
    /// `None` when it is a different text.
    fn same_text(&self, old: Pg, old_rect: &R, quadpoints: Option<&[f64]>, new: Pg, found: &TextResult) -> Option<f64> {
        let mut marked = quad_rects(quadpoints.unwrap_or(&[]), old.rect().height());
        if marked.is_empty() { marked.push(*old_rect); }
        let h = new.rect().height();
        text_agrees(&Self::marked_text(old, &marked), &Self::marked_text(new, &quad_rects(&found.quads, h)), || {
            let hit = R::new(found.rect[0], h - found.rect[3], found.rect[2], h - found.rect[1]);
            Self::hit_context_score(new, &Self::local_context(old, old_rect, 16), &Self::row_context(old, old_rect), &hit)
        })
    }

    /// Find a note of a page without a counterpart on the new `pages`, by the
    /// text it marks or, when `marks_text` is not set or it marks none, by the
    /// texts around it.
    fn find_unmatched(&self, old_i: usize, pages: std::ops::RangeInclusive<usize>, rect: R, quadpoints: Option<&[f64]>, marks_text: bool) -> Option<(usize, Found)> {
        let old = self.old_pg(old_i);
        let pages = pages.filter(|&i| sections_match(&self.old_sections[old_i], &self.new_sections[i]));
        let mut best: Option<(f64, usize, Found)> = None;
        let by_text = marks_text && !Self::marked_text(old, &[rect]).is_empty();
        for i in pages {
            let new = self.new_pg(i);
            let found = if by_text {
                self.find_text_based_position(old, new, rect, quadpoints)
                    .and_then(|t| Some((self.same_text(old, &rect, quadpoints, new, &t)? + self.context_score(old, &rect, i) / 100.0, Found::Text(t))))
            } else {
                let o = self.find_precise_offset(old, new, rect, &[], false, true);
                (o.count >= 4).then_some((o.count as f64, Found::Nearby(o.dx, o.dy)))
            };
            if let Some((score, found)) = found {
                if best.as_ref().is_none_or(|b| score > b.0) { best = Some((score, i, found)); }
            }
        }
        best.map(|(_, i, found)| (i, found))
    }

    fn find_best_text_match(&self, old_i: usize, mapped: i64, old_rect: R, quadpoints: Option<&[f64]>) -> (Option<TextResult>, Option<usize>) {
        let old = self.old_pg(old_i);
        let source_text: Vec<char> = strip(&self.old.text_clip(old_i, old_rect)).chars()
            .filter(|c| *c != '\n' && !crate::py_unicode::is_space(*c) && *c != '\u{f09f}' && *c != '\u{2022}').collect();
        let n_new = self.new.len() as i64;
        let section = &self.old_sections[old_i];
        if (0..n_new).contains(&mapped) && sections_match(section, &self.new_sections[mapped as usize]) {
            if let Some(r) = self.find_text_based_position(old, self.new_pg(mapped as usize), old_rect, quadpoints) { return (Some(r), Some(mapped as usize)); }
        }
        let mut best: (Option<TextResult>, Option<usize>, f64) = (None, None, f64::NEG_INFINITY);
        for offset in [-1i64, 1, -2, 2, -3, 3] {
            let c = mapped + offset;
            if !(0..n_new).contains(&c) { continue; }
            let c = c as usize;
            if !sections_match(section, &self.new_sections[c]) { continue; }
            let Some(result) = self.find_text_based_position(old, self.new_pg(c), old_rect, quadpoints) else { continue };
            if self.same_text(old, &old_rect, quadpoints, self.new_pg(c), &result).is_none() { continue; }
            let candidate = self.compact_text(c);
            let score = self.context_score(old, &old_rect, c) * 10.0 + partial_ratio_chars(&source_text, &candidate) - (offset.abs() as f64) * 1.5;
            if score > best.2 { best = (Some(result), Some(c), score); }
        }
        (best.0, best.1)
    }

    /// `search_for(code)` hits near the expected column, and the best by y.
    fn code_hit(&self, old: Pg, src: &R, code: &str, target: usize) -> Option<(f64, R)> {
        let tp = self.new_pg(target);
        let expected_x = src.x0 / old.rect().width().max(1.0) * tp.rect().width();
        let hits: Vec<R> = self.new.search_for(target, code).into_iter().filter(|h| (h.x0 - expected_x).abs() < tp.rect().width() * 0.12).collect();
        if hits.is_empty() { return None; }
        let expected_y = src.y0 / old.rect().height().max(1.0) * tp.rect().height();
        let best = first_min(hits.iter().copied(), |h| (h.y0 - expected_y).abs())?;
        Some(((best.y0 - expected_y).abs(), best))
    }

    fn split_multi_item_square(&self, old_i: usize, old_rect: R, mapped: i64) -> Vec<(usize, R)> {
        if old_rect.width() < 200.0 || old_rect.height() < 100.0 { return Vec::new(); }
        let old = self.old_pg(old_i);
        let mut items: Vec<(String, R)> = Vec::new();
        let mut seen: HashSet<(String, String)> = HashSet::new();
        for w in self.old.words_sorted(old_i) {
            if !old_rect.intersects(&w.r) { continue; }
            if w.r.x0 > old_rect.x0 + old_rect.width() * 0.3 { continue; }
            for code in codes3(&w.text) {
                let key = (code.clone(), format!("{:.1}", w.r.y0));
                if !seen.contains(&key) { items.push((code, w.r)); seen.insert(key); }
            }
        }
        if !items.is_empty() {
            let col = items.iter().map(|i| i.1.x0).fold(f64::INFINITY, f64::min);
            items.retain(|i| (i.1.x0 - col).abs() <= 12.0);
        }
        items.sort_by(|a, b| a.1.y0.partial_cmp(&b.1.y0).unwrap().then(a.1.x0.partial_cmp(&b.1.x0).unwrap()));
        if items.len() < 4 { return Vec::new(); }
        let n_new = self.new.len() as i64;
        // (source_index, target_idx, target_rect)
        let mut mapped_items: Vec<(usize, usize, R)> = Vec::new();
        for (si, (code, rect)) in items.iter().enumerate() {
            let mut cands: Vec<(usize, f64, R)> = Vec::new();
            for offset in [0i64, -1, 1, -2, 2, -3, 3] {
                let c = mapped + offset;
                if !(0..n_new).contains(&c) { continue; }
                let c = c as usize;
                if !sections_match(&self.old_sections[old_i], &self.new_sections[c]) { continue; }
                if let Some((d, hit)) = self.code_hit(old, rect, code, c) { cands.push((c, d, hit)); }
            }
            if !cands.is_empty() {
                cands.sort_by(|a, b| (a.0 as i64 - mapped).abs().cmp(&(b.0 as i64 - mapped).abs()).then(a.1.partial_cmp(&b.1).unwrap()));
                mapped_items.push((si, cands[0].0, cands[0].2));
            }
        }
        if mapped_items.len() < 4 { return Vec::new(); }
        if mapped_items.windows(2).any(|w| w[1].1 < w[0].1) { return Vec::new(); }
        let mut groups: Vec<Vec<(usize, usize, R)>> = Vec::new();
        for it in mapped_items {
            match groups.last_mut() { Some(g) if g[0].1 == it.1 => g.push(it), _ => groups.push(vec![it]) }
        }
        if groups.len() < 2 || groups.len() > 3 || groups.iter().any(|g| g.len() < 2) { return Vec::new(); }
        let mut out = Vec::new();
        for g in &groups {
            let target = g[0].1;
            let tr = self.new.rect(target);
            let (first, last) = (g[0].0, g[g.len() - 1].0);
            let x_shift = median(g.iter().map(|it| it.2.x0 - items[it.0].1.x0).collect());
            let x0 = (old_rect.x0 + x_shift).max(0.0);
            let x1 = (old_rect.x1 + x_shift).min(tr.width());
            let top_pad = if first == 0 { items[first].1.y0 - old_rect.y0 } else { ((items[first].1.y0 - items[first - 1].1.y1) / 2.0).min(12.0) };
            let y0 = (g.iter().map(|it| it.2.y0).fold(f64::INFINITY, f64::min) - top_pad).max(0.0);
            let gaps: Vec<f64> = (first..(last + 1).min(items.len() - 1)).filter(|&i| items[i + 1].1.y0 > items[i].1.y1).map(|i| items[i + 1].1.y0 - items[i].1.y1).collect();
            let half_row = if gaps.is_empty() { 18.0 } else { median(gaps) / 2.0 };
            let bottom_pad = half_row.max(10.0).min((old_rect.y1 - items[last].1.y1).max(10.0));
            let y1 = (g.iter().map(|it| it.2.y1).fold(f64::NEG_INFINITY, f64::max) + bottom_pad).min(tr.height());
            out.push((target, R::new(x0, y0, x1, y1)));
        }
        out
    }

    fn line_codes(&self, old_i: usize, old_rect: &R) -> Vec<(String, R)> {
        let line_x = (old_rect.x0 + old_rect.x1) / 2.0;
        let mut items = Vec::new();
        for w in self.old.words_sorted(old_i) {
            if w.r.y1 < old_rect.y0 - 2.0 || w.r.y0 > old_rect.y1 + 2.0 { continue; }
            if !(w.r.x0 - 12.0 <= line_x && line_x <= w.r.x1 + 12.0) { continue; }
            for code in codes3(&w.text) { items.push((code, w.r)); }
        }
        items
    }

    fn split_code_column_line(&self, old_i: usize, old_rect: R, mapped: i64) -> Vec<(usize, (f64, f64), (f64, f64))> {
        if old_rect.height() < 60.0 || old_rect.width() > 20.0 { return Vec::new(); }
        let old = self.old_pg(old_i);
        let line_x = (old_rect.x0 + old_rect.x1) / 2.0;
        let mut items = self.line_codes(old_i, &old_rect);
        if !items.is_empty() {
            let col = items.iter().map(|i| i.1.x0).fold(f64::INFINITY, f64::min);
            items.retain(|i| (i.1.x0 - col).abs() <= 12.0);
            let mut counts: Vec<(char, usize)> = Vec::new();
            for (code, _) in &items {
                let p = code.chars().next().unwrap();
                match counts.iter_mut().find(|c| c.0 == p) { Some(c) => c.1 += 1, None => counts.push((p, 1)) }
            }
            let mut dom = counts[0];
            for c in &counts[1..] { if c.1 > dom.1 { dom = *c; } }
            if dom.1 >= 3 { items.retain(|i| i.0.starts_with(dom.0)); }
        }
        if items.len() < 3 { return Vec::new(); }
        let n_new = self.new.len() as i64;
        let mut mapped_items: Vec<(R, usize, R)> = Vec::new();
        for (code, rect) in &items {
            let mut cands: Vec<(usize, f64, R)> = Vec::new();
            for offset in [0i64, -1, 1, -2, 2, -3, 3] {
                let c = mapped + offset;
                if !(0..n_new).contains(&c) { continue; }
                let c = c as usize;
                if !sections_match(&self.old_sections[old_i], &self.new_sections[c]) { continue; }
                if let Some((d, hit)) = self.code_hit(old, rect, code, c) { cands.push((c, d, hit)); }
            }
            if cands.is_empty() { continue; }
            cands.sort_by(|a, b| (a.0 as i64 - mapped).abs().cmp(&(b.0 as i64 - mapped).abs()).then(a.1.partial_cmp(&b.1).unwrap()));
            mapped_items.push((*rect, cands[0].0, cands[0].2));
        }
        if mapped_items.len() < 3 { return Vec::new(); }
        let mut groups: Vec<Vec<(R, usize, R)>> = Vec::new();
        for it in mapped_items {
            match groups.last_mut() { Some(g) if g[0].1 == it.1 => g.push(it), _ => groups.push(vec![it]) }
        }
        if groups.len() > 3 || groups.iter().any(|g| g.len() < 2) { return Vec::new(); }
        groups.iter().map(|g| {
            let target = g[0].1;
            let h = self.new.rect(target).height();
            let x = median(g.iter().map(|it| it.2.x0).collect()) + median(g.iter().map(|it| line_x - it.0.x0).collect());
            let y0 = g.iter().map(|it| it.2.y0).fold(f64::INFINITY, f64::min) - 4.0;
            let y1 = g.iter().map(|it| it.2.y1).fold(f64::NEG_INFINITY, f64::max) + 4.0;
            (target, (x, y0.max(0.0)), (x, h.min(y1)))
        }).collect()
    }

    fn align_vertical_line_by_nearby_codes(&self, old_i: usize, old_rect: R, mapped: i64) -> Vec<(usize, (f64, f64), (f64, f64))> {
        if old_rect.height() < 60.0 || old_rect.width() > 20.0 { return Vec::new(); }
        let old = self.old_pg(old_i);
        let line_x = (old_rect.x0 + old_rect.x1) / 2.0;
        let n_new = self.new.len() as i64;
        let mut by_page: Vec<(usize, Vec<(R, R)>)> = Vec::new();
        for (code, src) in self.line_codes(old_i, &old_rect) {
            let mut cands: Vec<(i64, usize, R)> = Vec::new();
            for offset in [0i64, -1, 1, -2, 2, -3, 3] {
                let c = mapped + offset;
                if !(0..n_new).contains(&c) { continue; }
                let c = c as usize;
                if !sections_match(&self.old_sections[old_i], &self.new_sections[c]) { continue; }
                let tw = self.new.rect(c).width();
                let expected_x = src.x0 / old.rect().width().max(1.0) * tw;
                let hits: Vec<R> = self.new.search_for(c, &code).into_iter().filter(|h| (h.x0 - expected_x).abs() < tw * 0.12).collect();
                if let Some(hit) = first_min(hits.iter().copied(), |h| (h.x0 - expected_x).abs()) { cands.push((offset.abs(), c, hit)); }
            }
            if let Some((_, c, hit)) = first_min(cands.iter().copied(), |x| x.0 as f64) {
                match by_page.iter_mut().find(|p| p.0 == c) { Some(p) => p.1.push((src, hit)), None => by_page.push((c, vec![(src, hit)])) }
            }
        }
        let mut lines = Vec::new();
        for (target, pairs) in &by_page {
            if pairs.len() < 2 { continue; }
            let h = self.new.rect(*target).height();
            let x = median(pairs.iter().map(|p| p.1.x0).collect()) + median(pairs.iter().map(|p| line_x - p.0.x0).collect());
            let y0 = (pairs.iter().map(|p| p.1.y0).fold(f64::INFINITY, f64::min) - 4.0).max(0.0);
            let y1 = h.min(pairs.iter().map(|p| p.1.y1).fold(f64::NEG_INFINITY, f64::max) + 4.0);
            lines.push((*target, (x, y0), (x, y1)));
        }
        lines.sort_by_key(|l| l.0);
        lines
    }

    fn align_horizontal_line(&self, old_i: usize, old_rect: R, mapped: i64) -> Option<(usize, (f64, f64), (f64, f64))> {
        if old_rect.width() < 120.0 || old_rect.height() > 20.0 { return None; }
        let old = self.old_pg(old_i);
        let line_y = (old_rect.y0 + old_rect.y1) / 2.0;
        let anchors: Vec<(String, R)> = self.old.words_sorted(old_i).iter().filter(|w| ((w.r.y0 + w.r.y1) / 2.0 - line_y).abs() <= 26.0)
            .map(|w| (no_ws(&w.text), w.r)).filter(|(t, _)| (2..=20).contains(&plen(t))).collect();
        if anchors.is_empty() { return None; }
        let n_new = self.new.len() as i64;
        let mut votes: Vec<(usize, Vec<f64>)> = Vec::new();
        for offset in [0i64, -1, 1, -2, 2, -3, 3] {
            let c = mapped + offset;
            if !(0..n_new).contains(&c) { continue; }
            let c = c as usize;
            if !sections_match(&self.old_sections[old_i], &self.new_sections[c]) { continue; }
            let tw = self.new.rect(c).width();
            let mut offsets = Vec::new();
            for (text, src) in &anchors {
                let hits = self.new.search_for(c, text);
                if hits.is_empty() { continue; }
                let expected_x = src.x0 / old.rect().width().max(1.0) * tw;
                let hit = first_min(hits.iter().copied(), |h| (h.x0 - expected_x).abs()).unwrap();
                if (hit.x0 - expected_x).abs() > tw * 0.18 { continue; }
                offsets.push((hit.y0 + hit.y1 - src.y0 - src.y1) / 2.0);
            }
            if !offsets.is_empty() { votes.push((c, offsets)); }
        }
        if votes.is_empty() { return None; }
        let mut best = 0;
        for i in 1..votes.len() {
            let key = |k: usize| (votes[k].1.len() as i64, -((votes[k].0 as i64 - mapped).abs()));
            if key(i) > key(best) { best = i; }
        }
        let (target, offsets) = &votes[best];
        if offsets.len() < 2 { return None; }
        let tr = self.new.rect(*target);
        let dy = median(offsets.clone());
        let y = (line_y + dy).max(0.0).min(tr.height());
        let ow = old.rect().width();
        Some((*target, (old_rect.x0 / ow * tr.width(), y), (old_rect.x1 / ow * tr.width(), y)))
    }

    fn find_same_row_reference(note: &R, processed: &[Entry]) -> Option<(f64, f64, usize)> {
        let mut best: Option<(f64, f64, f64, usize)> = None;
        for e in processed.iter().filter(|e| e.direct) {
            let r = e.rect;
            let vertical = (r.y0 - note.y1).max(note.y0 - r.y1).max(0.0);
            if vertical > 14.0 { continue; }
            let center = ((r.y0 + r.y1) / 2.0 - (note.y0 + note.y1) / 2.0).abs();
            let horizontal = (r.x0 - note.x1).max(note.x0 - r.x1).max(0.0);
            let key = vertical * 100.0 + center * 10.0 + horizontal * 0.01;
            if best.is_none_or(|b| key < b.0) { best = Some((key, e.dx, e.dy, e.target)); }
        }
        best.map(|b| (b.1, b.2, b.3))
    }

    fn find_code_row_anchor(&self, old_i: usize, note: &R, mapped: usize) -> Option<(f64, f64, usize)> {
        let old = self.old_pg(old_i);
        let mut best: Option<(f64, String, R)> = None;
        for w in self.old.words_sorted(old_i) {
            let codes = codes3(&w.text);
            let r = w.r;
            if codes.is_empty() || r.x1 > note.x0 + 20.0 || r.x0 > old.rect().width() * 0.30 { continue; }
            let vertical = (r.y0 - note.y1).max(note.y0 - r.y1).max(0.0);
            if vertical > 10.0 { continue; }
            let center = ((r.y0 + r.y1) / 2.0 - (note.y0 + note.y1) / 2.0).abs();
            let key = vertical * 100.0 + center;
            if best.as_ref().is_none_or(|b| key < b.0) { best = Some((key, codes[0].clone(), r)); }
        }
        let (_, code, src) = best?;
        let target = mapped;
        if target >= self.new.len() { return None; }
        if !sections_match(&self.old_sections[old_i], &self.new_sections[target]) { return None; }
        let (_, t) = self.code_hit(old, &src, &code, target)?;
        Some((t.x0 - src.x0, ((t.y0 + t.y1) - (src.y0 + src.y1)) / 2.0, target))
    }
}

// ------------------------------------------------------------------ main pipeline

/// One annotation placed on a page of the new PDF.
enum Placed { Moved(ObjectId), Copy(Dictionary) }

/// Read the mapping CSV like `pd.read_csv(..., encoding="utf-8-sig")`:
/// `(old_index, new_index)` in first-insertion order (later rows overwrite).
pub fn read_mapping(path: &Path) -> Res<Vec<(i64, i64)>> {
    let mut reader = csv::ReaderBuilder::new().flexible(true).from_path(path)?;
    let headers: Vec<String> = reader.headers()?.iter().map(|h| h.trim_start_matches('\u{feff}').trim().to_owned()).collect();
    let col = |name: &str| headers.iter().position(|h| h == name).ok_or_else(|| format!("Missing {name} column"));
    let (old_col, new_col) = (col("Old_Page")?, col("New_Page")?);
    let mut out: Vec<(i64, i64)> = Vec::new();
    for row in reader.records() {
        let row = row?;
        let new = row.get(new_col).unwrap_or("").trim();
        if new.is_empty() || new.eq_ignore_ascii_case("nan") { continue; }
        let old: f64 = row.get(old_col).unwrap_or("").trim().parse()?;
        let new: f64 = new.parse()?;
        let (o, n) = (old as i64 - 1, new as i64 - 1);
        match out.iter_mut().find(|e| e.0 == o) { Some(e) => e.1 = n, None => out.push((o, n)) }
    }
    Ok(out)
}

/// The annotation `id` moved by `(dx, dy)`, or to the rectangle `found` for its text.
fn moved(doc: &Document, id: ObjectId, sub: &[u8], r: &[f64; 4], (dx, dy): (f64, f64), found: Option<[f64; 4]>) -> Option<Dictionary> {
    let mut d = doc.get_object(id).ok()?.as_dict().ok()?.clone();
    if is_markup(sub) || sub == b"Line" {
        for key in [&b"AP"[..], b"RD", b"IT"] { if truthy(doc, &d, key) { d.remove(key); } }
    } else if sub == b"FreeText" && (dx.abs() > 0.1 || dy.abs() > 0.1) && truthy(doc, &d, b"AP") {
        d.remove(b"AP");
    }
    d.set("Rect", arr4(&found.unwrap_or([r[0] + dx, r[1] - dy, r[2] + dx, r[3] - dy])));
    if found.is_none() || !is_markup(sub) {
        for key in [&b"QuadPoints"[..], b"Vertices", b"L"] {
            if let Some(pts) = num_array(doc, &d, key) {
                let shifted: Vec<f64> = pts.iter().enumerate().map(|(i, v)| if i % 2 == 0 { v + dx } else { v - dy }).collect();
                d.set(key, arr4(&shifted));
            }
        }
    }
    if let Some(Object::Array(paths)) = dict_get(doc, &d, b"InkList").cloned() {
        if !paths.is_empty() {
            let ink: Vec<Object> = paths.iter().map(|p| {
                let pts: Vec<f64> = resolve(doc, p).as_array().map(|a| a.iter().filter_map(|v| num(doc, v)).collect()).unwrap_or_default();
                arr4(&pts.iter().enumerate().map(|(i, v)| if i % 2 == 0 { v + dx } else { v - dy }).collect::<Vec<_>>())
            }).collect();
            d.set("InkList", Object::Array(ink));
        }
    }
    Some(d)
}

/// The rectangle of a note that marks the text of `t`.
fn rect_on_text(sub: &[u8], r: &[f64; 4], t: &TextResult) -> [f64; 4] {
    if !is_markup(sub) { return std::array::from_fn(|i| t.rect[i] + r[i] - t.old_rect[i]); }
    let min = |i: usize| t.quads.iter().skip(i).step_by(2).copied().fold(f64::INFINITY, f64::min);
    let max = |i: usize| t.quads.iter().skip(i).step_by(2).copied().fold(f64::NEG_INFINITY, f64::max);
    [min(0), min(1), max(0), max(1)]
}

/// The subtype, rectangle and `/QuadPoints` of an annotation.
fn info(doc: &Document, id: ObjectId) -> Option<(Vec<u8>, [f64; 4], Option<Vec<f64>>)> {
    let d = doc.get_object(id).ok()?.as_dict().ok()?;
    if !truthy(doc, d, b"Rect") { return None; }
    let r = num_array(doc, d, b"Rect")?;
    if r.len() < 4 { return None; }
    let sub = dict_get(doc, d, b"Subtype").and_then(|o| o.as_name().ok()).unwrap_or(b"").to_vec();
    Some((sub, [r[0], r[1], r[2], r[3]], num_array(doc, d, b"QuadPoints")))
}

/// Bullets of symbol fonts, which other fonts show as an empty box.
fn is_symbol_glyph(c: char) -> bool { ('\u{e000}'..='\u{f8ff}').contains(&c) }

/// The new page where the content of an unmatched old page would be, counted
/// from the matched pages `(old, new)` before and after it.
fn expected_page(page: usize, before: Option<(usize, usize)>, after: Option<(usize, usize)>, count: usize) -> usize {
    let guess = match (before, after) {
        (Some((old, new)), _) => new + (page - old),
        (None, Some((old, new))) => new.saturating_sub(old - page),
        (None, None) => page,
    };
    // Not past the next matched page, whose content comes later.
    let last = after.map_or(count - 1, |(_, new)| new.saturating_sub(1).max(before.map_or(0, |b| b.1)));
    guess.min(last)
}

/// Place the notes of the old pages that have no counterpart.
fn place_unmatched(m: &Migrator, odoc: &mut Document, old_pages: &[ObjectId], mapping: &[(i64, i64)], placed: &mut Vec<(usize, Placed)>, summary: &mut Summary) -> Res<()> {
    let mapped: std::collections::BTreeMap<usize, usize> = mapping.iter().filter(|(o, n)| *o >= 0 && (0..m.new.len() as i64).contains(n))
        .map(|&(o, n)| (o as usize, n as usize)).collect();
    for (oi, &page) in old_pages.iter().enumerate() {
        if mapped.contains_key(&oi) { continue; }
        let before = mapped.range(..oi).next_back().map(|(o, n)| (*o, *n));
        let after = mapped.range(oi..).next().map(|(o, n)| (*o, *n));
        let (from, to) = (before.map_or(0, |b| b.1), after.map_or(m.new.len() - 1, |a| a.1));
        let expected = expected_page(oi, before, after, m.new.len());
        let height = m.old.rect(oi).height();
        // Popups and replies go where the note they belong to goes.
        let mut followers = Vec::new();
        let mut targets: HashMap<ObjectId, usize> = HashMap::new();
        for id in page_annots(odoc, page) {
            let d = odoc.get_object(id)?.as_dict()?;
            let kind = dict_get(odoc, d, b"Subtype").and_then(|o| o.as_name().ok()).unwrap_or(b"").to_vec();
            if let Some(owner) = [&b"IRT"[..], b"Parent"].iter().find_map(|key| d.get(key).ok()?.as_reference().ok()) { followers.push((id, owner)); continue; }
            if [&b"Popup"[..], b"Link", b"Widget"].contains(&kind.as_slice()) { continue; }
            let note = info(odoc, id).map(|(_, r, quads)| (r, R::new(r[0], height - r[3], r[2], height - r[1]), quads));
            let marks_text = is_markup(&kind) || [&b"Square"[..], b"Circle", b"Redact"].contains(&kind.as_slice());
            let place = note.as_ref().and_then(|(r, rect, quads)| {
                let (target, found) = m.find_unmatched(oi, from..=to, *rect, quads.as_deref(), marks_text)?;
                let d = match found {
                    Found::Nearby(dx, dy) => moved(odoc, id, &kind, r, (dx, dy), None)?,
                    Found::Text(t) => {
                        let new_rect = rect_on_text(&kind, r, &t);
                        let mut d = moved(odoc, id, &kind, r, (new_rect[0] - r[0], r[1] - new_rect[1]), Some(new_rect))?;
                        if is_markup(&kind) { d.set("QuadPoints", arr4(&t.quads)); }
                        d
                    }
                };
                Some((target, d))
            });
            if let Some((target, d)) = place {
                *odoc.get_object_mut(id)? = Object::Dictionary(d);
                placed.push((target, Placed::Moved(id)));
                targets.insert(id, target);
                summary.relocated += 1;
            } else {
                placed.push((expected, Placed::Moved(id)));
                targets.insert(id, expected);
                let own = dict_get(odoc, odoc.get_object(id)?.as_dict()?, b"Contents").and_then(|o| lopdf::decode_text_string(o).ok()).unwrap_or_default();
                let mut text = strip(&own).to_owned();
                if text.is_empty() && marks_text {
                    if let Some((_, rect, _)) = &note { text = no_ws(&m.old.text_clip(oi, *rect)); }
                }
                summary.unsure.push(Unsure { page: oi + 1, new_page: expected + 1, kind: String::from_utf8_lossy(&kind).into_owned(), text: text.chars().filter(|c| !is_symbol_glyph(*c)).take(60).collect() });
            }
            summary.copied += 1;
        }
        for (id, owner) in followers {
            if let Some(&target) = targets.get(&owner) { placed.push((target, Placed::Moved(id))); }
        }
    }
    Ok(())
}

/// `migrate_all_to_pdf(old_pdf, new_pdf, csv_mapping, output_pdf, diff_pages_str)`.
pub fn migrate_all_to_pdf(old_pdf: &Path, new_pdf: &Path, csv_mapping: &Path, output_pdf: &Path, diff_pages: &[i64]) -> Res<Summary> {
    let mut odoc = Document::load(old_pdf)?;
    let mut ndoc = Document::load(new_pdf)?;
    let old_text = PyDoc::open(old_pdf)?;
    let new_text = PyDoc::open(new_pdf)?;
    let mapping = read_mapping(csv_mapping)?;
    let mut reverse: HashMap<i64, i64> = HashMap::new();
    for &(o, n) in &mapping { reverse.insert(n, o); }
    let old_pages: Vec<ObjectId> = odoc.get_pages().values().copied().collect();
    let new_pages: Vec<ObjectId> = ndoc.get_pages().values().copied().collect();
    if old_pages.len() != old_text.len() || new_pages.len() != new_text.len() { return Err("page count mismatch between PDF readers".into()); }

    let m = Migrator {
        old: &old_text, new: &new_text,
        old_sections: get_pdf_sections(&old_text), new_sections: get_pdf_sections(&new_text),
        old_ft: old_pages.iter().map(|p| freetext_rects(&odoc, *p)).collect(),
        new_ft: new_pages.iter().map(|p| freetext_rects(&ndoc, *p)).collect(),
        anchors: RefCell::new(HashMap::new()), compact: RefCell::new(HashMap::new()),
        norm: RefCell::new(HashMap::new()), blocks: RefCell::new(HashMap::new()),
    };
    let (n_old, n_new) = (old_text.len() as i64, new_text.len() as i64);
    let mut placed: Vec<(usize, Placed)> = Vec::new();
    let mut summary = Summary::default();
    let vote_types: [&[u8]; 8] = [b"Highlight", b"Underline", b"StrikeOut", b"Squiggly", b"Square", b"Circle", b"Redact", b"Text"];
    let text_types: [&[u8]; 7] = [b"Highlight", b"Underline", b"StrikeOut", b"Squiggly", b"Square", b"Circle", b"Redact"];

    for &(old_idx, new_idx) in &mapping {
        if old_idx >= n_old || new_idx >= n_new || old_idx < 0 || new_idx < 0 { continue; }
        let (oi, ni) = (old_idx as usize, new_idx as usize);
        let annots = page_annots(&mut odoc, old_pages[oi]);
        if annots.is_empty() { continue; }
        let old_h = old_text.rect(oi).height();

        // Stage 1: vote for the page the text marks agree on.
        let mut votes: Vec<(usize, usize, usize)> = Vec::new(); // (idx, weight, count)
        for &id in &annots {
            let Some((sub, r, qp)) = info(&odoc, id) else { continue };
            if !vote_types.contains(&sub.as_slice()) { continue; }
            let old_rect_f = R::new(r[0], old_h - r[3], r[2], old_h - r[1]);
            let text = strip(&old_text.text_clip(oi, old_rect_f)).replace('\n', "");
            let weight = text.chars().filter(|c| !crate::py_unicode::is_space(*c) && *c != '\u{f09f}' && *c != '\u{2022}').count();
            if weight < 6 { continue; }
            let (res, matched) = m.find_best_text_match(oi, new_idx, old_rect_f, qp.as_deref());
            if res.is_some() {
                let idx = matched.unwrap();
                match votes.iter_mut().find(|v| v.0 == idx) { Some(v) => { v.1 += weight; v.2 += 1 } None => votes.push((idx, weight, 1)) }
            }
        }
        let mut consensus = ni;
        if !votes.is_empty() {
            let key = |v: &(usize, usize, usize)| (v.1, v.2, -((v.0 as i64 - new_idx).abs()));
            let mut best = votes[0];
            for v in &votes[1..] { if key(v) > key(&best) { best = *v; } }
            let mapped_weight = votes.iter().find(|v| v.0 == ni).map_or(0, |v| v.1);
            if best.0 != ni && best.2 >= 2 && best.1 as f64 > mapped_weight as f64 * 1.15 { consensus = best.0; }
        }

        // Stage 2: place every annotation.
        let mut processed: Vec<Entry> = Vec::new();
        for &id in &annots {
            let Some((sub, r, old_qp)) = info(&odoc, id) else { continue };
            let old_rect_f = R::new(r[0], old_h - r[3], r[2], old_h - r[1]);
            let has_p = odoc.get_object(id).ok().and_then(|o| o.as_dict().ok()).is_some_and(|d| truthy(&odoc, d, b"P"));
            if sub == b"Square" {
                let rects = m.split_multi_item_square(oi, old_rect_f, new_idx);
                if !rects.is_empty() {
                    for (target, tr) in rects {
                        let mut copy = odoc.get_object(id)?.as_dict()?.clone();
                        let h = new_text.rect(target).height();
                        copy.set("Rect", arr4(&[tr.x0, h - tr.y1, tr.x1, h - tr.y0]));
                        if !has_p { copy.remove(b"P"); }
                        placed.push((target, Placed::Copy(copy)));
                        summary.copied += 1;
                        summary.relocated += 1;
                    }
                    continue;
                }
            }
            if sub == b"Line" {
                let mut lines = m.split_code_column_line(oi, old_rect_f, new_idx);
                if lines.is_empty() { lines = m.align_vertical_line_by_nearby_codes(oi, old_rect_f, new_idx); }
                if lines.is_empty() { lines = m.align_horizontal_line(oi, old_rect_f, new_idx).into_iter().collect(); }
                if !lines.is_empty() {
                    for (target, s, e) in lines {
                        let mut copy = odoc.get_object(id)?.as_dict()?.clone();
                        let h = new_text.rect(target).height();
                        for key in [&b"AP"[..], b"RD", b"BE"] { if truthy(&odoc, &copy, key) { copy.remove(key); } }
                        copy.set("L", arr4(&[s.0, h - s.1, e.0, h - e.1]));
                        let pad = ((e.0 - s.0).abs() / 2.0 + 0.5).max(1.5);
                        copy.set("Rect", arr4(&[s.0.min(e.0) - pad, h - s.1.max(e.1) - pad, s.0.max(e.0) + pad, h - s.1.min(e.1) + pad]));
                        placed.push((target, Placed::Copy(copy)));
                        summary.copied += 1;
                        summary.relocated += 1;
                    }
                    continue;
                }
            }

            let local = consensus;
            let mut target = local;
            let (mut dx, mut dy) = (0.0f64, 0.0f64);
            let mut text_result: Option<TextResult> = None;
            let mut new_rect_annot = [0.0f64; 4];
            let mut status: &'static str = "未群組";
            if text_types.contains(&sub.as_slice()) {
                let (res, matched) = m.find_best_text_match(oi, local as i64, old_rect_f, old_qp.as_deref());
                if let Some(tr) = res {
                    target = matched.unwrap();
                    if is_markup(&sub) {
                        if let Ok(Object::Dictionary(d)) = odoc.get_object_mut(id) { d.set("QuadPoints", arr4(&tr.quads)); }
                    }
                    new_rect_annot = rect_on_text(&sub, &r, &tr);
                    dx = new_rect_annot[0] - r[0];
                    dy = r[1] - new_rect_annot[1];
                    if sub == b"Square" && (r[2] - r[0]) < 50.0 {
                        if let Some(same) = Migrator::find_same_row_reference(&old_rect_f, &processed) {
                            let proposed_width = new_rect_annot[2] - new_rect_annot[0];
                            if same.2 == target && proposed_width > (r[2] - r[0]) * 1.5 && ((dx - same.0).abs() > 6.0 || (dy - same.1).abs() > 6.0) {
                                dx = same.0;
                                dy = same.1;
                                new_rect_annot = [r[0] + dx, r[1] - dy, r[2] + dx, r[3] - dy];
                            }
                        }
                    }
                    text_result = Some(tr);
                    if is_markup(&sub) && target != ni {
                        let neighbour = processed.iter().any(|e| e.target == ni && (e.rect.y0 - old_rect_f.y1).max(old_rect_f.y0 - e.rect.y1).max(0.0) <= 22.0);
                        if neighbour {
                            if let Some(q) = &old_qp {
                                if let Ok(Object::Dictionary(d)) = odoc.get_object_mut(id) { d.set("QuadPoints", arr4(q)); }
                            }
                            text_result = None;
                            target = ni;
                        }
                    }
                }
            }

            if text_result.is_none() {
                if sub == b"FreeText" {
                    let code_row = m.find_code_row_anchor(oi, &old_rect_f, local);
                    let same_row = Migrator::find_same_row_reference(&old_rect_f, &processed);
                    let (mut bdx, mut bdy, mut bt, mut bs);
                    if let Some(c) = code_row {
                        (bdx, bdy, bt, bs) = (c.0, c.1, c.2, "code-row-anchor");
                    } else if let Some(s) = same_row {
                        (bdx, bdy, bt, bs) = (s.0, s.1, s.2, "同列錨點");
                    } else {
                        let mut best_count = -1i64;
                        (bdx, bdy, bt, bs) = (0.0, 0.0, local, "兜底零位移");
                        let c = local;
                        if c < new_text.len() && sections_match(&m.old_sections[oi], &m.new_sections[c]) {
                            let o = m.find_precise_offset(m.old_pg(oi), m.new_pg(c), old_rect_f, &[], false, true);
                            if o.count > best_count || (o.count == best_count && 0 < (bt as i64 - local as i64).abs()) {
                                best_count = o.count;
                                (bdx, bdy, bt, bs) = (o.dx, o.dy, c, o.status);
                            }
                        }
                        if best_count < 2 { (bdx, bdy, bt, bs) = (0.0, 0.0, local, "conservative-no-shift"); }
                    }
                    if old_rect_f.height() >= 35.0 {
                        let o = m.find_precise_offset(m.old_pg(oi), m.new_pg(local), old_rect_f, &[], false, true);
                        if o.count >= 4 && o.dx.abs() <= 45.0 && o.dy.abs() <= 100.0 { (bdx, bdy, bt, bs) = (o.dx, o.dy, local, "long-note-local-anchor"); }
                    }
                    if bt != local || bdy.abs() > 100.0 || bdx.abs() > 45.0 { (bdx, bdy, bt, bs) = (0.0, 0.0, local, "conservative-keep-page-position"); }
                    target = bt;
                    dx = bdx;
                    dy = bdy;
                    status = bs;
                } else if is_markup(&sub) {
                    target = local;
                    dx = 0.0;
                    dy = 0.0;
                } else {
                    let o = m.find_precise_offset(m.old_pg(oi), m.new_pg(local), old_rect_f, &processed, true, false);
                    status = o.status;
                    if o.status == GROUP && o.target.is_some() {
                        target = o.target.unwrap();
                        dx = o.dx;
                        dy = o.dy;
                    } else {
                        let mut best_count = -1i64;
                        let (mut bdx, mut bdy, mut bt) = (0.0, 0.0, local);
                        for offset in [0i64, 1, -1, 2] {
                            let c = local as i64 + offset;
                            if !(0..n_new).contains(&c) { continue; }
                            let c = c as usize;
                            if !sections_match(&m.old_sections[oi], &m.new_sections[c]) { continue; }
                            let o = m.find_precise_offset(m.old_pg(oi), m.new_pg(c), old_rect_f, &[], true, false);
                            if (o.status == PRECISE || o.status == WEAK) && o.count > best_count {
                                best_count = o.count;
                                (bdx, bdy, bt) = (o.dx, o.dy, c);
                            }
                        }
                        if bt != local && best_count < 3 {
                            target = local;
                            dx = 0.0;
                            dy = 0.0;
                        } else {
                            target = bt;
                            dx = bdx;
                            dy = bdy;
                        }
                    }
                }
            }
            let _ = status;
            let direct = text_result.is_some() || status != GROUP;
            processed.push(Entry { rect: old_rect_f, dx, dy, target, direct });

            let found = text_result.is_some().then_some(new_rect_annot);
            let Some(mut d) = moved(&odoc, id, &sub, &r, (dx, dy), found) else { continue };
            if !has_p { d.remove(b"P"); }
            *odoc.get_object_mut(id)? = Object::Dictionary(d);
            placed.push((target, Placed::Moved(id)));
            summary.copied += 1;
            if dx != 0.0 || dy != 0.0 || target != ni { summary.relocated += 1; }
        }
    }

    place_unmatched(&m, &mut odoc, &old_pages, &mapping, &mut placed, &mut summary)?;
    write_output(&odoc, &mut ndoc, &old_pages, &new_pages, placed)?;
    add_diff_bookmarks(&mut ndoc, &new_pages, &new_text, diff_pages, &reverse);
    ndoc.save(output_pdf)?;
    Ok(summary)
}

/// Copy the placed annotations (and everything they reference) into the new
/// document, re-point `/P`, and append them to the target pages' `/Annots`.
fn write_output(odoc: &Document, ndoc: &mut Document, old_pages: &[ObjectId], new_pages: &[ObjectId], placed: Vec<(usize, Placed)>) -> Res<()> {
    let old_page_set: HashSet<ObjectId> = old_pages.iter().copied().collect();
    let mut ids: HashMap<ObjectId, ObjectId> = HashMap::new();
    fn clone(o: &Object, src: &Document, dst: &mut Document, ids: &mut HashMap<ObjectId, ObjectId>, pages: &HashSet<ObjectId>) -> Res<Object> {
        Ok(match o {
            Object::Reference(id) => {
                if pages.contains(id) { return Ok(Object::Null); }
                if let Some(t) = ids.get(id) { return Ok(Object::Reference(*t)); }
                let Ok(obj) = src.get_object(*id) else { return Ok(Object::Null) };
                let t = dst.new_object_id();
                ids.insert(*id, t);
                let copy = clone(obj, src, dst, ids, pages)?;
                dst.objects.insert(t, copy);
                Object::Reference(t)
            }
            Object::Array(a) => Object::Array(a.iter().map(|v| clone(v, src, dst, ids, pages)).collect::<Res<_>>()?),
            Object::Dictionary(d) => {
                let mut c = Dictionary::new();
                for (k, v) in d.iter() { c.set(k.clone(), clone(v, src, dst, ids, pages)?); }
                Object::Dictionary(c)
            }
            Object::Stream(s) => {
                let mut c = Dictionary::new();
                for (k, v) in s.dict.iter() { c.set(k.clone(), clone(v, src, dst, ids, pages)?); }
                Object::Stream(lopdf::Stream::new(c, s.content.clone()).with_compression(false))
            }
            other => other.clone(),
        })
    }
    for (target, p) in placed {
        let page_id = new_pages[target];
        let new_id = match p {
            Placed::Moved(id) => match clone(&Object::Reference(id), odoc, ndoc, &mut ids, &old_page_set)? { Object::Reference(t) => t, _ => continue },
            Placed::Copy(d) => {
                let c = clone(&Object::Dictionary(d), odoc, ndoc, &mut ids, &old_page_set)?;
                ndoc.add_object(c)
            }
        };
        if let Ok(Object::Dictionary(d)) = ndoc.get_object_mut(new_id) {
            if d.has(b"P") { d.set("P", Object::Reference(page_id)); }
        }
        append_annot(ndoc, page_id, new_id)?;
    }
    Ok(())
}

fn append_annot(doc: &mut Document, page: ObjectId, annot: ObjectId) -> Res<()> {
    let existing = doc.get_object(page)?.as_dict()?.get(b"Annots").ok().cloned();
    match existing {
        Some(Object::Reference(aid)) => {
            if let Ok(Object::Array(a)) = doc.get_object_mut(aid) { a.push(Object::Reference(annot)); return Ok(()); }
            let d = doc.get_object_mut(page)?.as_dict_mut()?;
            d.set("Annots", Object::Array(vec![Object::Reference(annot)]));
        }
        Some(Object::Array(mut a)) => {
            a.push(Object::Reference(annot));
            doc.get_object_mut(page)?.as_dict_mut()?.set("Annots", Object::Array(a));
        }
        _ => { doc.get_object_mut(page)?.as_dict_mut()?.set("Annots", Object::Array(vec![Object::Reference(annot)])); }
    }
    Ok(())
}

fn pdf_text_string(s: &str) -> Object {
    if s.is_ascii() { return Object::String(s.as_bytes().to_vec(), lopdf::StringFormat::Literal); }
    let mut bytes = vec![0xFE, 0xFF];
    for u in s.encode_utf16() { bytes.extend(u.to_be_bytes()); }
    Object::String(bytes, lopdf::StringFormat::Hexadecimal)
}

/// The diff bookmarks of `migrate_all_to_pdf`, appended as top-level items.
fn add_diff_bookmarks(doc: &mut Document, pages: &[ObjectId], text: &PyDoc, diff_pages: &[i64], reverse: &HashMap<i64, i64>) {
    let items: Vec<(String, usize)> = diff_pages.iter().filter(|p| **p >= 1 && (**p as usize) <= pages.len()).map(|&p| {
        let title = match reverse.get(&(p - 1)) {
            Some(o) => format!("內容變更 (原 p.{} -> 新 p.{p})", o + 1),
            None => format!("新增內容 (新 p.{p})"),
        };
        (title, p as usize - 1)
    }).collect();
    if items.is_empty() { return; }
    let root_id = match doc.trailer.get(b"Root").and_then(|o| o.as_reference()) { Ok(id) => id, Err(_) => return };
    let outlines_id = match doc.get_object(root_id).ok().and_then(|o| o.as_dict().ok()).and_then(|d| d.get(b"Outlines").ok()).and_then(|o| o.as_reference().ok()) {
        Some(id) => id,
        None => {
            let id = doc.add_object(lopdf::dictionary! { "Type" => "Outlines", "Count" => 0 });
            if let Ok(d) = doc.get_object_mut(root_id).and_then(|o| o.as_dict_mut()) { d.set("Outlines", Object::Reference(id)); }
            id
        }
    };
    let mut last = doc.get_object(outlines_id).ok().and_then(|o| o.as_dict().ok()).and_then(|d| d.get(b"Last").ok()).and_then(|o| o.as_reference().ok());
    let mut first = doc.get_object(outlines_id).ok().and_then(|o| o.as_dict().ok()).and_then(|d| d.get(b"First").ok()).and_then(|o| o.as_reference().ok());
    let added = items.len() as i64;
    for (title, page) in items {
        let h = text.rect(page).height();
        let mut item = lopdf::dictionary! {
            "Title" => pdf_text_string(&title),
            "Parent" => Object::Reference(outlines_id),
            "Dest" => Object::Array(vec![Object::Reference(pages[page]), Object::Name(b"XYZ".to_vec()), Object::Integer(0), Object::Real(h as f32), Object::Integer(0)])
        };
        if let Some(prev) = last { item.set("Prev", Object::Reference(prev)); }
        let id = doc.add_object(item);
        if let Some(prev) = last {
            if let Ok(d) = doc.get_object_mut(prev).and_then(|o| o.as_dict_mut()) { d.set("Next", Object::Reference(id)); }
        }
        if first.is_none() { first = Some(id); }
        last = Some(id);
    }
    if let Ok(d) = doc.get_object_mut(outlines_id).and_then(|o| o.as_dict_mut()) {
        if let Some(f) = first { d.set("First", Object::Reference(f)); }
        if let Some(l) = last { d.set("Last", Object::Reference(l)); }
        let count = d.get(b"Count").and_then(|c| c.as_i64()).unwrap_or(0);
        d.set("Count", Object::Integer(if count >= 0 { count + added } else { count - added }));
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_mark_changes_page_only_for_the_same_text() {
        let agrees = |a: &str, b: &str, context: f64| text_agrees(&a.chars().collect::<Vec<_>>(), &b.chars().collect::<Vec<_>>(), || context).is_some();
        assert!(agrees("西濱快速公路曾文溪橋段新建工程", "西濱快速公路曾文溪橋段新建工程", 0.0));
        assert!(!agrees("提升危險物品車輛運送安全管理", "主要機械設備及車輛使用情形", 100.0));
        // A changed number must not go to another number, nor to the same number elsewhere.
        assert!(!agrees("176224", "122766861246061811240557", 100.0));
        assert!(!agrees("176224", "176224", 20.0));
        assert!(agrees("176224", "176224", 90.0));
        assert!(!agrees("", "", 100.0));
    }

    #[test]
    fn unmatched_pages_are_expected_between_their_neighbours() {
        assert_eq!(expected_page(22, Some((16, 16)), Some((23, 23)), 204), 22);
        assert_eq!(expected_page(99, Some((96, 96)), Some((101, 97)), 204), 96);
        assert_eq!(expected_page(89, Some((88, 88)), Some((90, 94)), 459), 89);
        assert_eq!(expected_page(0, None, Some((2, 4)), 10), 2);
        assert_eq!(expected_page(12, Some((9, 8)), None, 10), 9);
        assert_eq!(expected_page(3, None, Some((5, 0)), 10), 0);
    }

    #[test]
    fn quads_become_rectangles_from_the_top_of_the_page() {
        let quads = quad_rects(&[10.0, 90.0, 30.0, 90.0, 10.0, 80.0, 30.0, 80.0], 100.0);
        assert_eq!(quads, vec![R::new(10.0, 10.0, 30.0, 20.0)]);
        assert!(quad_rects(&[1.0, 2.0], 100.0).is_empty());
    }
}
