//! Mark the reported differences in a copy of either PDF.

use super::{Report, Res};
use crate::pymu::R;
use mupdf::{document::Location, link::LinkDestination, outline::Outline, color::AnnotationColor, pdf::{PdfAnnotationType, PdfDocument}, DestinationKind, Quad};
use std::{collections::BTreeMap, path::Path};

#[derive(Clone, Copy, PartialEq)]
pub enum Side { Old, New }

/// Join marks of one line when they are at most three points apart.
fn merge(mut rects: Vec<R>) -> Vec<R> {
    rects.sort_by(|a, b| a.y0.total_cmp(&b.y0));
    let mut lines: Vec<Vec<R>> = Vec::new();
    for r in rects {
        match lines.last_mut() {
            Some(line) if (r.y0 - line[0].y0).abs() <= 5.0 => line.push(r),
            _ => lines.push(vec![r]),
        }
    }
    let mut merged: Vec<R> = Vec::new();
    for mut line in lines {
        line.sort_by(|a, b| a.x0.total_cmp(&b.x0));
        let first = merged.len();
        for r in line {
            match merged[first..].last_mut() {
                Some(last) if r.x0 <= last.x1 + 3.0 => *last = last.or(&r),
                _ => merged.push(r),
            }
        }
    }
    merged
}

pub fn write_marked(source: &Path, report: &Report, side: Side, output: &Path) -> Res<()> {
    let mut regions: BTreeMap<usize, Vec<R>> = BTreeMap::new();
    for change in &report.changes {
        for &(page, x0, y0, x1, y1) in if side == Side::Old { &change.old_marks } else { &change.new_marks } {
            regions.entry(page).or_default().push(R::new(x0, y0, x1, y1));
        }
    }
    if regions.is_empty() {
        std::fs::copy(source, output)?;
        return Ok(());
    }
    let (red, green, blue) = if side == Side::Old { (1.0, 0.65, 0.0) } else { (0.0, 0.7, 1.0) };
    let mut doc = PdfDocument::open(source.to_string_lossy().as_ref())?;
    let mut outlines = doc.outlines()?;
    for (page_number, rects) in regions {
        let mut page = doc.load_pdf_page(page_number as i32)?;
        for r in merge(rects) {
            let mut annot = page.create_annotation(PdfAnnotationType::Highlight)?;
            let r = mupdf::Rect::new(r.x0 as f32, r.y0 as f32, r.x1 as f32, r.y1 as f32);
            annot.set_quad_points([Quad::from(r)])?;
            annot.set_color(AnnotationColor::Rgb { red, green, blue })?;
            annot.set_opacity(0.25)?;
            annot.update()?;
        }
        outlines.push(Outline {
            title: format!("內容差異（PDF p.{}）", page_number + 1),
            uri: None,
            dest: Some(LinkDestination {
                loc: Location { chapter: 0, page_in_chapter: page_number as u32, page_number: page_number as u32 },
                kind: DestinationKind::Fit,
            }),
            down: Vec::new(),
        });
    }
    doc.set_outlines(&outlines)?;
    doc.save(&output.to_string_lossy())?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn marks_of_one_line_are_joined() {
        let r = |x: f64, y: f64| R::new(x, y, x + 9.0, y + 10.0);
        assert_eq!(merge(vec![r(20.0, 1.0), r(10.0, 0.0), r(60.0, 0.0), r(10.0, 30.0)]),
            vec![R::new(10.0, 0.0, 29.0, 11.0), r(60.0, 0.0), r(10.0, 30.0)]);
    }
}
