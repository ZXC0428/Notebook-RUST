//! PyMuPDF 1.26 text extraction, reproduced on the mupdf crate, for the note
//! migration port (`pdf_annotation_migrate.py` calls `page.get_text(...)`
//! and `page.search_for(...)` throughout).
//!
//! * Text pages are built from a display list of the *whole* page, annotations
//!   included, as PyMuPDF's `page_get_textpage` runs `fz_run_page`.
//! * A clip makes the text page's media box the clip and sets
//!   `FZ_STEXT_CLIP_RECT`, as PyMuPDF does.
//! * Characters are filtered with `JM_char_bbox` against the media box, and
//!   rectangles combine through `float` like PyMuPDF's `Rect` operators.

use crate::mapping::{py_char_quad, rect_of};
use crate::py_unicode;
use mupdf::{text_page::{TextBlockType, TextLine, TextPage}, Document, Quad, TextPageFlags};
use std::{cell::{OnceCell, RefCell}, collections::HashMap, error::Error};

const LIG: TextPageFlags = TextPageFlags::PRESERVE_LIGATURES;
const WS: TextPageFlags = TextPageFlags::PRESERVE_WHITESPACE;

fn text_flags() -> TextPageFlags { LIG | WS | TextPageFlags::CLIP | TextPageFlags::USE_CID_FOR_UNKNOWN_UNICODE }
fn dict_flags() -> TextPageFlags { text_flags() | TextPageFlags::PRESERVE_IMAGES }
fn search_flags() -> TextPageFlags { TextPageFlags::DEHYPHENATE | WS | LIG | TextPageFlags::CLIP }

// ------------------------------------------------------------------ Rect

/// `pymupdf.Rect` (Python floats).
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct R { pub x0: f64, pub y0: f64, pub x1: f64, pub y1: f64 }

fn f(v: f64) -> f64 { v as f32 as f64 }

impl R {
    pub const fn new(x0: f64, y0: f64, x1: f64, y1: f64) -> Self { R { x0, y0, x1, y1 } }
    pub fn from_f32(r: [f32; 4]) -> Self { R::new(r[0] as f64, r[1] as f64, r[2] as f64, r[3] as f64) }
    pub fn width(&self) -> f64 { (self.x1 - self.x0).max(0.0) }
    pub fn height(&self) -> f64 { (self.y1 - self.y0).max(0.0) }
    pub fn area(&self) -> f64 { self.width() * self.height() }
    pub fn is_empty(&self) -> bool { self.x0 >= self.x1 || self.y0 >= self.y1 }
    pub fn intersects(&self, o: &R) -> bool {
        !self.is_empty() && !o.is_empty() && self.x0 < o.x1 && o.x0 < self.x1 && self.y0 < o.y1 && o.y0 < self.y1
    }
    /// `self & o` (`Rect.intersect`, through `fz_intersect_rect`).
    pub fn and(&self, o: &R) -> R {
        if o.is_empty() { return *o; }
        if self.is_empty() { return *self; }
        R::new(f(self.x0.max(o.x0)), f(self.y0.max(o.y0)), f(self.x1.min(o.x1)), f(self.y1.min(o.y1)))
    }
    /// `self | o` (`Rect.include_rect`, through `fz_union_rect`).
    pub fn or(&self, o: &R) -> R {
        if o.is_empty() { return *self; }
        if self.is_empty() { return *o; }
        R::new(f(self.x0.min(o.x0)), f(self.y0.min(o.y0)), f(self.x1.max(o.x1)), f(self.y1.max(o.y1)))
    }
    fn to_mupdf(self) -> mupdf::Rect { mupdf::Rect::new(self.x0 as f32, self.y0 as f32, self.x1 as f32, self.y1 as f32) }
}

/// `fz_rect` arithmetic, with `None` as `fz_empty_rect`.
type FzR = Option<[f32; 4]>;
fn fz_empty(r: &[f32; 4]) -> bool { r[0] >= r[2] || r[1] >= r[3] }
fn fz_union(a: FzR, b: [f32; 4]) -> FzR {
    if fz_empty(&b) { return a; }
    match a {
        None => Some(b),
        Some(a) => Some([a[0].min(b[0]), a[1].min(b[1]), a[2].max(b[2]), a[3].max(b[3])]),
    }
}
/// `fz_union_rect` on raw rectangles (an empty operand is ignored).
fn fz_union_raw(a: [f32; 4], b: [f32; 4]) -> [f32; 4] {
    if fz_empty(&b) { return a; }
    if fz_empty(&a) { return b; }
    [a[0].min(b[0]), a[1].min(b[1]), a[2].max(b[2]), a[3].max(b[3])]
}
fn fz_overlap(a: &[f32; 4], b: &[f32; 4]) -> bool { !(a[0] >= b[2] || a[1] >= b[3] || a[2] <= b[0] || a[3] <= b[1]) }
fn fz_intersect_empty(a: &[f32; 4], b: &[f32; 4]) -> bool {
    if fz_empty(a) || fz_empty(b) { return true; }
    fz_empty(&[a[0].max(b[0]), a[1].max(b[1]), a[2].min(b[2]), a[3].min(b[3])])
}

// ------------------------------------------------------------------ text page snapshot

#[derive(Clone, Debug)]
struct SChar {
    c: i32,
    bbox: [f32; 4],
    quad: [f32; 8],
    size: f32,
    flags: u16,
    argb: u32,
    bidi: u16,
    font: std::rc::Rc<str>,
    font_flags: i32,
}

#[derive(Debug)]
struct SLine { bbox: [f32; 4], dir: (f32, f32), chars: Vec<SChar> }

#[derive(Debug)]
struct SBlock { text: bool, bbox: [f32; 4], lines: Vec<SLine> }

#[derive(Debug)]
struct SPage { mediabox: [f32; 4], blocks: Vec<SBlock> }

fn quad_arr(q: &Quad) -> [f32; 8] { [q.ul.x, q.ul.y, q.ur.x, q.ur.y, q.ll.x, q.ll.y, q.lr.x, q.lr.y] }

fn font_name(name: &str) -> &str {
    match name.find('+') { Some(6) => &name[7..], _ => name }
}

fn snapshot(tp: &TextPage, mediabox: [f32; 4], with_style: bool) -> SPage {
    let mut names: HashMap<String, std::rc::Rc<str>> = HashMap::new();
    let mut blocks = Vec::new();
    for block in tp.blocks() {
        let b = block.bounds();
        let text = block.r#type() == TextBlockType::Text;
        let mut lines = Vec::new();
        if text {
            for line in block.lines() {
                let lb = line.bounds();
                let dir = line.dir();
                let horizontal = matches!(line.wmode(), mupdf::WriteMode::Horizontal);
                let first_y = line.chars().next().map(|c| c.origin().y);
                let mut chars = Vec::new();
                for ch in line.chars() {
                    let quad = py_char_quad(&line, &ch);
                    let mut bbox = rect_of(&quad);
                    if !horizontal && bbox[3] < bbox[1] + ch.size() { bbox[1] = bbox[3] - ch.size(); }
                    let (font, font_flags) = if with_style { style_of(&line, &ch, first_y, horizontal, dir, &mut names) } else { (std::rc::Rc::from(""), 0) };
                    chars.push(SChar { c: ch.code(), bbox, quad: quad_arr(&quad), size: ch.size(), flags: ch.flags().bits(),
                        argb: ch.argb(), bidi: ch.bidi(), font, font_flags });
                }
                lines.push(SLine { bbox: [lb.x0, lb.y0, lb.x1, lb.y1], dir: (dir.x, dir.y), chars });
            }
        }
        blocks.push(SBlock { text, bbox: [b.x0, b.y0, b.x1, b.y1], lines });
    }
    SPage { mediabox, blocks }
}

fn style_of(_line: &TextLine, ch: &mupdf::text_page::TextChar, first_y: Option<f32>, horizontal: bool, dir: mupdf::Point,
            names: &mut HashMap<String, std::rc::Rc<str>>) -> (std::rc::Rc<str>, i32) {
    let mut flags = 0;
    if horizontal && dir.x == 1.0 && dir.y == 0.0 {
        if let Some(y0) = first_y {
            if (ch.origin().y as f64) < y0 as f64 - ch.size() as f64 * 0.1 { flags += 1; }
        }
    }
    let Some(font) = ch.font() else { return (std::rc::Rc::from(""), flags) };
    if font.is_italic() { flags += 2; }
    if font.is_serif() { flags += 4; }
    if font.is_monospaced() { flags += 8; }
    if font.is_bold() { flags += 16; }
    let full_name = font.name();
    let name = font_name(&full_name);
    let rc = names.entry(name.to_owned()).or_insert_with(|| std::rc::Rc::from(name)).clone();
    (rc, flags)
}

fn chr(c: i32) -> char { char::from_u32(c as u32).unwrap_or('\u{FFFD}') }

// ------------------------------------------------------------------ outputs

/// A `get_text("words")` tuple.
#[derive(Clone, Debug)]
pub struct Word { pub r: R, pub text: String }

/// One span of `get_text("dict")`.
#[derive(Clone, Debug)]
pub struct Span { pub bbox: R, pub text: String }

/// One char of `get_text("rawdict")`.
#[derive(Clone, Debug)]
pub struct RawChar { pub bbox: R, pub c: char }

/// One line of `get_text("rawdict")`.
pub struct RawLine { pub bbox: R, pub chars: Vec<FontChar> }
/// A character of a [`RawLine`]; `font` has no subset prefix.
pub struct FontChar { pub bbox: R, pub c: char, pub font: std::rc::Rc<str> }

fn print_text(p: &SPage) -> String {
    let mut out = String::new();
    for block in p.blocks.iter().filter(|b| b.text) {
        for line in &block.lines {
            let mut last = 0i32;
            for ch in &line.chars {
                if fz_overlap(&p.mediabox, &ch.bbox) { last = ch.c; out.push(chr(ch.c)); }
            }
            if last != 10 && last > 0 { out.push('\n'); }
        }
    }
    out
}

fn extract_words(p: &SPage) -> Vec<Word> {
    let mut words = Vec::new();
    let mut last_rtl = false;
    let mut wbbox: FzR = None;
    for block in p.blocks.iter() {
        if !block.text { continue; }
        for line in &block.lines {
            let mut buff = String::new();
            let mut buflen = 0usize;
            for ch in &line.chars {
                if !fz_overlap(&p.mediabox, &ch.bbox) { continue; }
                if buflen == 0 && ch.c == 0x200d { continue; }
                let delimiter = ch.c <= 32 || ch.c == 160 || (0x202a..=0x202e).contains(&ch.c);
                let rtl = (0x590..=0x900).contains(&ch.c);
                if delimiter || rtl != last_rtl {
                    if buflen == 0 && delimiter { continue; }
                    if let Some(b) = wbbox.take() { words.push(Word { r: R::from_f32(b), text: std::mem::take(&mut buff) }); }
                    buff.clear();
                    buflen = 0;
                    if delimiter { continue; }
                }
                buff.push(chr(ch.c));
                last_rtl = rtl;
                buflen += 1;
                wbbox = fz_union(wbbox, ch.bbox);
            }
            if buflen > 0 {
                if let Some(b) = wbbox.take() { words.push(Word { r: R::from_f32(b), text: buff }); }
            }
        }
    }
    words
}

/// `get_text_words(sort=True)`'s line-wise sort with tolerance 3.
fn sort_words(mut words: Vec<Word>) -> Vec<Word> {
    if words.is_empty() { return words; }
    words.sort_by(|a, b| a.r.y1.partial_cmp(&b.r.y1).unwrap().then(a.r.x0.partial_cmp(&b.r.x0).unwrap()));
    let mut out = Vec::with_capacity(words.len());
    let mut iter = words.into_iter();
    let first = iter.next().unwrap();
    let mut lrect = first.r;
    let mut line = vec![first];
    for w in iter {
        if (w.r.y0 - lrect.y0).abs() <= 3.0 || (w.r.y1 - lrect.y1).abs() <= 3.0 {
            lrect = lrect.or(&w.r);
            line.push(w);
        } else {
            line.sort_by(|a, b| a.r.x0.partial_cmp(&b.r.x0).unwrap());
            out.append(&mut line);
            lrect = w.r;
            line.push(w);
        }
    }
    line.sort_by(|a, b| a.r.x0.partial_cmp(&b.r.x0).unwrap());
    out.append(&mut line);
    out
}

/// `JM_make_textpage_dict` → spans (text or chars) of every kept line, with
/// the line's number.
fn dict_spans(p: &SPage, mut on_span: impl FnMut(usize, R, &[&SChar])) {
    let tp = p.mediabox;
    let mut number = 0;
    for block in &p.blocks {
        if fz_intersect_empty(&tp, &block.bbox) { continue; }
        if !block.text { continue; }
        for line in &block.lines {
            if fz_intersect_empty(&tp, &line.bbox) { continue; }
            number += 1;
            let mut current: Vec<&SChar> = Vec::new();
            let mut style: Option<(f32, i32, u16, u32, &str, u16)> = None;
            let mut span_rect: [f32; 4] = [0.0; 4];
            for ch in &line.chars {
                if !fz_overlap(&tp, &ch.bbox) { continue; }
                let s = (ch.size, ch.font_flags, ch.flags & !TEXT_SYNTHETIC, ch.argb, &*ch.font, ch.bidi);
                if style != Some(s) {
                    if style.is_some() {
                        on_span(number, R::from_f32(span_rect), &current);
                        current.clear();
                    }
                    style = Some(s);
                    span_rect = ch.bbox;
                }
                span_rect = fz_union_raw(span_rect, ch.bbox);
                current.push(ch);
            }
            if style.is_some() {
                if !fz_empty(&span_rect) { on_span(number, R::from_f32(span_rect), &current); }
            }
        }
    }
}

/// `FZ_STEXT_SYNTHETIC`, plus MuPDF 1.27's `SYNTHETIC_LARGE` (absent in PyMuPDF 1.26).
const TEXT_SYNTHETIC: u16 = mupdf::TextCharFlags::SYNTHETIC.bits() | mupdf::TextCharFlags::SYNTHETIC_LARGE.bits();

/// `JM_search_stext_page` + `TextPage.search(quads=False)`.
fn search(p: &SPage, needle: &str) -> Vec<R> {
    if needle.is_empty() { return Vec::new(); }
    let mut hay: Vec<char> = Vec::new();
    for block in p.blocks.iter().filter(|b| b.text) {
        for line in &block.lines {
            for ch in &line.chars { if fz_overlap(&p.mediabox, &ch.bbox) { hay.push(chr(ch.c)); } }
            hay.push('\n');
        }
        hay.push('\n');
    }
    let needle: Vec<char> = needle.chars().collect();
    let mut quads: Vec<[f32; 8]> = Vec::new();
    let Some((mut begin, mut end)) = find_string(&hay, 0, &needle) else { return Vec::new() };
    let mut inside = false;
    let mut h = 0usize;
    'outer: for block in p.blocks.iter().filter(|b| b.text) {
        for line in &block.lines {
            for ch in &line.chars {
                if !fz_overlap(&p.mediabox, &ch.bbox) { continue; }
                loop {
                    if !inside && h >= begin { inside = true; }
                    if inside {
                        if h < end { highlight(&mut quads, line, ch); break; }
                        inside = false;
                        match find_string(&hay, h, &needle) {
                            None => break 'outer,
                            Some((b, e)) => { begin = b; end = e; continue; }
                        }
                    }
                    break;
                }
                h += 1;
            }
            h += 1;
        }
        h += 1;
    }
    // quads → rects, joining overlapping rects on the same line
    let mut rects: Vec<R> = quads.iter().map(|q| {
        let xs = [q[0], q[2], q[4], q[6]];
        let ys = [q[1], q[3], q[5], q[7]];
        let mn = |v: [f32; 4]| v.iter().copied().fold(f32::INFINITY, f32::min) as f64;
        let mx = |v: [f32; 4]| v.iter().copied().fold(f32::NEG_INFINITY, f32::max) as f64;
        R::new(mn(xs), mn(ys), mx(xs), mx(ys))
    }).collect();
    let mut i = 0;
    while i + 1 < rects.len() {
        let (v1, v2) = (rects[i], rects[i + 1]);
        if v1.y1 != v2.y1 || v1.and(&v2).is_empty() { i += 1; continue; }
        rects[i] = v1.or(&v2);
        rects.remove(i + 1);
    }
    rects
}

fn canon(c: char) -> char {
    match c {
        '\u{A0}' | '\u{2028}' | '\u{2029}' | '\r' | '\n' | '\t' => ' ',
        'A'..='Z' => c.to_ascii_lowercase(),
        _ => c,
    }
}

/// `match_string(s[start:], needle)`: end index (relative) or None.
fn match_string(s: &[char], needle: &[char]) -> Option<usize> {
    let get = |v: &[char], i: usize| if i < v.len() { canon(v[i]) } else { '\0' };
    let (mut h, mut n, mut e) = (0usize, 0usize, 0usize);
    let mut hc = get(s, h); h += 1;
    let mut nc = get(needle, n); n += 1;
    while hc == nc {
        if nc == '\0' { break; }
        e = h;
        if hc == ' ' {
            loop { hc = get(s, h); h += 1; if hc != ' ' { break; } }
        } else { hc = get(s, h); h += 1; }
        if nc == ' ' {
            loop { nc = get(needle, n); n += 1; if nc != ' ' { break; } }
        } else { nc = get(needle, n); n += 1; }
    }
    if nc != '\0' { None } else { Some(e) }
}

fn find_string(hay: &[char], from: usize, needle: &[char]) -> Option<(usize, usize)> {
    for i in from..hay.len() {
        if let Some(e) = match_string(&hay[i..], needle) { return Some((i, i + e)); }
    }
    None
}

fn highlight(quads: &mut Vec<[f32; 8]>, line: &SLine, ch: &SChar) {
    let vfuzz = ch.size as f64 * 0.1;
    let hfuzz = ch.size as f64 * 0.2;
    let q = ch.quad;
    if let Some(end) = quads.last_mut() {
        let (dx_, dy_) = (line.dir.0 as f64, line.dir.1 as f64);
        let hd = |a: (f32, f32), b: (f32, f32)| { let (dx, dy) = (b.0 as f64 - a.0 as f64, b.1 as f64 - a.1 as f64); (dx * dx_ + dy * dy_).abs() as f32 as f64 };
        let vd = |a: (f32, f32), b: (f32, f32)| { let (dx, dy) = (b.0 as f64 - a.0 as f64, b.1 as f64 - a.1 as f64); (dx * dy_ + dy * dx_).abs() as f32 as f64 };
        let (end_ur, end_lr) = ((end[2], end[3]), (end[6], end[7]));
        let (ch_ul, ch_ll) = ((q[0], q[1]), (q[4], q[5]));
        if hd(end_lr, ch_ll) < hfuzz && vd(end_lr, ch_ll) < vfuzz && hd(end_ur, ch_ul) < hfuzz && vd(end_ur, ch_ul) < vfuzz {
            end[2] = q[2]; end[3] = q[3]; end[6] = q[6]; end[7] = q[7];
            return;
        }
    }
    quads.push(q);
}

// ------------------------------------------------------------------ document

/// PyMuPDF bundles Droid Sans Fallback and uses it for every non-embedded CJK
/// font; the mupdf crate is built without CJK fonts, so register the same one.
struct CjkFonts;
static DROID: &[u8] = include_bytes!("../vendor/fonts/DroidSansFallbackFull.ttf");
impl mupdf::FontLoader for CjkFonts {
    fn load_cjk_font(&self, _name: &str, _ordering: mupdf::CjkFontOrdering, _serif: bool) -> Option<mupdf::Font> {
        mupdf::Font::from_bytes("Droid Sans Fallback Regular", DROID).ok()
    }
    /// Chinese in text annotations; without this it is read as NUL characters.
    fn load_fallback_font(&self, _script: u32, _language: u32, _hints: mupdf::FontHints) -> Option<mupdf::Font> {
        mupdf::Font::from_bytes("Droid Sans Fallback Regular", DROID).ok()
    }
}

/// Install the CJK fallback font (idempotent).
pub fn install_cjk_font() {
    static ONCE: std::sync::Once = std::sync::Once::new();
    ONCE.call_once(|| mupdf::set_font_loader(CjkFonts));
}

struct PageCache {
    rect: R,
    page: OnceCell<mupdf::Page>,
    text_page: OnceCell<SPage>,
    dict_page: OnceCell<SPage>,
    search_page: OnceCell<SPage>,
    text: OnceCell<String>,
    words: OnceCell<Vec<Word>>,
    words_sorted: OnceCell<Vec<Word>>,
    spans: OnceCell<Vec<Span>>,
    chars: OnceCell<Vec<RawChar>>,
    searches: RefCell<HashMap<String, Vec<R>>>,
    clipped: RefCell<HashMap<[u32; 4], String>>,
}

/// Make every cropped or shifted page start at the PDF origin, uncropped.
fn uncrop_pages(doc: &Document) -> Result<(), mupdf::Error> {
    let pdf = mupdf::pdf::PdfDocument::try_from(doc.clone())?;
    let read = |page: &mupdf::pdf::PdfObject, key: &str| -> Result<Option<[f32; 4]>, mupdf::Error> {
        let Some(b) = page.get_dict_inheritable(key)? else { return Ok(None) };
        if !b.is_array()? || b.len()? != 4 { return Ok(None); }
        let mut v = [0.0; 4];
        for (i, x) in v.iter_mut().enumerate() {
            let Some(n) = b.get_array(i as i32)? else { return Ok(None) };
            *x = n.as_float()?;
        }
        Ok(Some([v[0].min(v[2]), v[1].min(v[3]), v[0].max(v[2]), v[1].max(v[3])]))
    };
    for i in 0..pdf.page_count()? {
        let mut page = pdf.find_page(i)?;
        let Some(media) = read(&page, "MediaBox")? else { continue };
        let crop = read(&page, "CropBox")?.unwrap_or(media);
        if (media[0] == 0.0 && media[1] == 0.0 && crop == media) || media[2] <= 0.0 || media[3] <= 0.0 { continue; }
        for key in ["MediaBox", "CropBox"] {
            let mut b = pdf.new_array_with_capacity(4)?;
            for v in [0.0, 0.0, media[2], media[3]] { b.array_push(pdf.new_real(v)?)?; }
            page.dict_put(key, b)?;
        }
    }
    Ok(())
}

/// A document opened for PyMuPDF-style text queries (zero-based pages).
pub struct PyDoc { doc: Document, pages: Vec<PageCache> }

impl PyDoc {
    pub fn open(path: &std::path::Path) -> Result<Self, Box<dyn Error>> { Self::open_with(path, false) }

    /// Open with every page measured from the corner its notes are measured
    /// from. A cropped page is otherwise measured from its visible corner, and
    /// notes moved between pages cropped differently end up beside their text.
    /// Only this open copy changes, not the file.
    pub fn open_uncropped(path: &std::path::Path) -> Result<Self, Box<dyn Error>> { Self::open_with(path, true) }

    fn open_with(path: &std::path::Path, uncrop: bool) -> Result<Self, Box<dyn Error>> {
        install_cjk_font();
        let doc = Document::open(&path.to_string_lossy().into_owned())?;
        if uncrop { uncrop_pages(&doc)?; }
        let mut pages = Vec::new();
        for i in 0..doc.page_count()? {
            let b = doc.load_page(i)?.bounds()?;
            pages.push(PageCache {
                rect: R::new(0.0, 0.0, (b.x1 - b.x0) as f64, (b.y1 - b.y0) as f64),
                page: OnceCell::new(), text_page: OnceCell::new(), dict_page: OnceCell::new(), search_page: OnceCell::new(),
                text: OnceCell::new(), words: OnceCell::new(), words_sorted: OnceCell::new(), spans: OnceCell::new(),
                chars: OnceCell::new(), searches: RefCell::new(HashMap::new()), clipped: RefCell::new(HashMap::new()),
            });
        }
        Ok(PyDoc { doc, pages })
    }

    pub fn len(&self) -> usize { self.pages.len() }
    pub fn is_empty(&self) -> bool { self.pages.is_empty() }
    /// `page.rect`.
    pub fn rect(&self, i: usize) -> R { self.pages[i].rect }

    fn page(&self, i: usize) -> &mupdf::Page {
        self.pages[i].page.get_or_init(|| self.doc.load_page(i as i32).expect("page"))
    }

    fn bounds(&self, i: usize) -> [f32; 4] {
        let b = self.page(i).bounds().expect("bounds");
        [b.x0, b.y0, b.x1, b.y1]
    }

    fn make(&self, i: usize, flags: TextPageFlags, clip: Option<R>, style: bool) -> SPage { self.make_with(i, flags, clip, style, true) }

    fn make_with(&self, i: usize, flags: TextPageFlags, clip: Option<R>, style: bool, annots: bool) -> SPage {
                let (mediabox, flags, clip) = match clip {
            Some(c) => { let m = c.to_mupdf(); ([m.x0, m.y0, m.x1, m.y1], flags | TextPageFlags::CLIP_RECT, m) }
            None => { let b = self.bounds(i); (b, flags, mupdf::Rect::new(0.0, 0.0, 0.0, 0.0)) }
        };
        let tp = self.page(i).to_text_page_in(flags, mupdf::Rect::new(mediabox[0], mediabox[1], mediabox[2], mediabox[3]), clip, annots).expect("text page");
        snapshot(&tp, mediabox, style)
    }

    fn text_page(&self, i: usize) -> &SPage { self.pages[i].text_page.get_or_init(|| self.make(i, text_flags(), None, false)) }

    /// `page.get_text("text", clip=clip)` after deleting every annotation
    /// (`page.delete_annot` for all of `page.annots()`): only the page contents.
    pub fn text_clip_contents(&self, i: usize, clip: R) -> String {
        print_text(&self.make_with(i, text_flags(), Some(clip), false, false))
    }

    /// `page.get_text()`.
    pub fn text(&self, i: usize) -> &str { self.pages[i].text.get_or_init(|| print_text(self.text_page(i))) }

    /// `page.get_text("text", clip=clip)`.
    pub fn text_clip(&self, i: usize, clip: R) -> String {
        let key = [clip.x0 as f32, clip.y0 as f32, clip.x1 as f32, clip.y1 as f32].map(f32::to_bits);
        if let Some(t) = self.pages[i].clipped.borrow().get(&key) { return t.clone(); }
        let t = print_text(&self.make(i, text_flags(), Some(clip), false));
        self.pages[i].clipped.borrow_mut().insert(key, t.clone());
        t
    }

    /// `page.get_text("words")`.
    pub fn words(&self, i: usize) -> &[Word] { self.pages[i].words.get_or_init(|| extract_words(self.text_page(i))) }

    /// `page.get_text("words", sort=True)`.
    pub fn words_sorted(&self, i: usize) -> &[Word] { self.pages[i].words_sorted.get_or_init(|| sort_words(self.words(i).to_vec())) }

    fn dict_page(&self, i: usize) -> &SPage { self.pages[i].dict_page.get_or_init(|| self.make(i, dict_flags(), None, true)) }

    /// Spans of `page.get_text("dict")`, in order.
    pub fn spans(&self, i: usize) -> &[Span] {
        self.pages[i].spans.get_or_init(|| {
            let mut out = Vec::new();
            dict_spans(self.dict_page(i), |_, bbox, chars| out.push(Span { bbox, text: chars.iter().map(|c| chr(c.c)).collect() }));
            out
        })
    }

    /// Chars of `page.get_text("rawdict")`, in order.
    pub fn raw_chars(&self, i: usize) -> &[RawChar] {
        self.pages[i].chars.get_or_init(|| {
            let mut out = Vec::new();
            dict_spans(self.dict_page(i), |_, _, chars| out.extend(chars.iter().map(|c| RawChar { bbox: R::from_f32(c.bbox), c: chr(c.c) })));
            out
        })
    }

    /// Lines of `page.get_text("rawdict")`, in order.
    pub fn raw_lines(&self, i: usize) -> Vec<RawLine> {
        let mut out: Vec<RawLine> = Vec::new();
        let mut last = 0;
        dict_spans(self.dict_page(i), |number, bbox, chars| {
            if number != last { out.push(RawLine { bbox, chars: Vec::new() }); last = number; }
            let line = out.last_mut().unwrap();
            line.bbox = line.bbox.or(&bbox);
            line.chars.extend(chars.iter().map(|c| FontChar { bbox: R::from_f32(c.bbox), c: chr(c.c), font: c.font.clone() }));
        });
        out
    }

    /// Whether `page.get_text("dict")` has a picture.
    pub fn has_image(&self, i: usize) -> bool {
        let page = self.dict_page(i);
        page.blocks.iter().any(|b| !b.text && !fz_intersect_empty(&page.mediabox, &b.bbox))
    }

    /// `page.get_drawings()`.
    pub fn drawings(&self, i: usize) -> Vec<mupdf::drawing::Drawing> { self.page(i).drawings().unwrap_or_default() }

    /// Whether `page.get_textbox(area)` is more than white space.
    pub fn has_text_in(&self, i: usize, area: &R) -> bool {
        let area = [area.x0 as f32, area.y0 as f32, area.x1 as f32, area.y1 as f32];
        self.text_page(i).blocks.iter().filter(|b| b.text).flat_map(|b| &b.lines).flat_map(|l| &l.chars)
            .any(|c| !(9..=13).contains(&c.c) && c.c != 32 && fz_overlap(&area, &c.bbox))
    }

    /// `page.search_for(needle)`.
    pub fn search_for(&self, i: usize, needle: &str) -> Vec<R> {
        if let Some(r) = self.pages[i].searches.borrow().get(needle) { return r.clone(); }
        let page = self.pages[i].search_page.get_or_init(|| self.make(i, search_flags(), None, false));
        let r = search(page, needle);
        self.pages[i].searches.borrow_mut().insert(needle.to_owned(), r.clone());
        r
    }
}

/// Python `str.strip()`.
pub fn strip(s: &str) -> &str { py_unicode::strip(s) }

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn search_matching_folds_case_and_whitespace() {
        let hay: Vec<char> = "ab\n\nCD e".chars().collect();
        assert_eq!(find_string(&hay, 0, &"b cd".chars().collect::<Vec<_>>()), Some((1, 6)));
        assert_eq!(find_string(&hay, 0, &"xyz".chars().collect::<Vec<_>>()), None);
    }

    #[test]
    fn rect_operators_follow_pymupdf() {
        let a = R::new(0.0, 0.0, 10.0, 10.0);
        let b = R::new(5.0, 5.0, 20.0, 8.0);
        assert!(a.intersects(&b));
        assert_eq!(a.and(&b), R::new(5.0, 5.0, 10.0, 8.0));
        assert_eq!(a.or(&b), R::new(0.0, 0.0, 20.0, 10.0));
        assert_eq!(R::new(1.0, 1.0, 1.0, 5.0).area(), 0.0);
    }

    #[test]
    fn cropped_pages_can_be_measured_like_their_notes() {
        use lopdf::{dictionary, Document, Object, Stream};
        let mut doc = Document::with_version("1.5");
        let pages = doc.new_object_id();
        let font = doc.add_object(dictionary! { "Type" => "Font", "Subtype" => "Type1", "BaseFont" => "Helvetica" });
        let content = doc.add_object(Stream::new(dictionary! {}, b"BT /F1 12 Tf 50 100 Td (Hello) Tj ET".to_vec()));
        let page = doc.add_object(dictionary! { "Type" => "Page", "Parent" => pages, "Contents" => content,
            "Resources" => dictionary! { "Font" => dictionary! { "F1" => font } } });
        // The boxes are inherited, and the crop takes 20 off the left and 30 off the top.
        let array = |v: [i64; 4]| Object::Array(v.into_iter().map(Object::Integer).collect());
        doc.objects.insert(pages, dictionary! { "Type" => "Pages", "Kids" => vec![page.into()], "Count" => 1,
            "MediaBox" => array([0, 0, 200, 200]), "CropBox" => array([20, 10, 190, 170]) }.into());
        let catalog = doc.add_object(dictionary! { "Type" => "Catalog", "Pages" => pages });
        doc.trailer.set("Root", catalog);
        let path = std::env::temp_dir().join(format!("notebook-rust-crop-{}.pdf", std::process::id()));
        doc.save(&path).unwrap();
        let before = std::fs::read(&path).unwrap();
        let (seen, whole) = (PyDoc::open(&path).unwrap(), PyDoc::open_uncropped(&path).unwrap());
        assert_eq!(whole.rect(0), R::new(0.0, 0.0, 200.0, 200.0));
        let (a, b) = (seen.spans(0)[0].bbox, whole.spans(0)[0].bbox);
        assert!((b.x0 - 50.0).abs() < 0.01 && (a.x0 - 30.0).abs() < 0.01, "{a:?} {b:?}");
        assert!((b.y0 - a.y0 - 30.0).abs() < 0.01, "{a:?} {b:?}");
        drop((seen, whole));
        assert_eq!(std::fs::read(&path).unwrap(), before);
        std::fs::remove_file(&path).unwrap();
    }

    #[test]
    fn font_names_in_other_encodings_can_be_read() {
        use lopdf::{dictionary, Document, Object, Stream};
        let mut doc = Document::with_version("1.5");
        let pages = doc.new_object_id();
        // "ABCDEF+" and a Chinese font name stored as Big5, as in a real yearbook.
        let name = Object::Name(b"ABCDEF+\xb7s\xb2\xd3\xa9\xfa\xc5\xe9".to_vec());
        let font = doc.add_object(dictionary! { "Type" => "Font", "Subtype" => "Type1", "BaseFont" => name });
        let content = doc.add_object(Stream::new(dictionary! {}, b"BT /F1 12 Tf 50 100 Td (Hello) Tj ET".to_vec()));
        let page = doc.add_object(dictionary! { "Type" => "Page", "Parent" => pages, "Contents" => content,
            "MediaBox" => vec![0.into(), 0.into(), 200.into(), 200.into()],
            "Resources" => dictionary! { "Font" => dictionary! { "F1" => font } } });
        doc.objects.insert(pages, dictionary! { "Type" => "Pages", "Kids" => vec![page.into()], "Count" => 1 }.into());
        let catalog = doc.add_object(dictionary! { "Type" => "Catalog", "Pages" => pages });
        doc.trailer.set("Root", catalog);
        let path = std::env::temp_dir().join(format!("notebook-rust-font-{}.pdf", std::process::id()));
        doc.save(&path).unwrap();
        let font = PyDoc::open(&path).unwrap().raw_lines(0)[0].chars[0].font.clone();
        std::fs::remove_file(&path).unwrap();
        assert_eq!(&*font, "\u{b7}s\u{b2}\u{d3}\u{a9}\u{fa}\u{c5}\u{e9}");
    }
}
