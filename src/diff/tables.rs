//! Ruled tables of a page: PyMuPDF's `page.find_tables()` with the default
//! "lines" strategy, reduced to what the comparison needs.

use crate::pymu::{PyDoc, R};
use mupdf::drawing::{Drawing, DrawingItem};
use std::collections::{HashMap, HashSet};

const TOLERANCE: f64 = 3.0;

pub struct Table {
    pub bbox: R,
    /// Bottom of the tallest cell in the first row. A title cell merged over
    /// two rows also reaches the second row.
    pub title_bottom: f64,
}

#[derive(Clone, Copy)]
struct Edge { x0: f64, top: f64, x1: f64, bottom: f64, width: f64, height: f64, horizontal: bool }

type Point = (f64, f64);

fn point(p: &mupdf::Point) -> Point { (p.x as f64, p.y as f64) }

/// An axis-parallel line inside the page, or nothing.
fn edge(a: Point, b: Point, page: &R) -> Option<Edge> {
    if (a.0 - b.0).abs() > TOLERANCE && (a.1 - b.1).abs() > TOLERANCE { return None; }
    let (x0, x1, y0, y1) = (a.0.min(b.0), a.0.max(b.0), a.1.min(b.1), a.1.max(b.1));
    if x0 > page.x1 || x1 < page.x0 || y0 > page.y1 || y1 < page.y0 { return None; }
    let (x0, x1, y0, y1) = (x0.max(page.x0), x1.min(page.x1), y0.max(page.y0), y1.min(page.y1));
    let (width, height) = (x1 - x0, y1 - y0);
    if width == 0.0 && height == 0.0 { return None; }
    Some(Edge { x0, top: y0, x1, bottom: y1, width, height, horizontal: y0 == y1 })
}

fn drawing_edges(drawing: &Drawing, page: &R, edges: &mut Vec<Edge>) {
    let mut add = |a: Point, b: Point| edges.extend(edge(a, b, page));
    for item in &drawing.items {
        match item {
            DrawingItem::Line(a, b) => add(point(a), point(b)),
            DrawingItem::Rect { rect, .. } => {
                let (x0, x1) = (rect.x0.min(rect.x1) as f64, rect.x0.max(rect.x1) as f64);
                let (y0, y1) = (rect.y0.min(rect.y1) as f64, rect.y0.max(rect.y1) as f64);
                let (width, height) = (x1 - x0, y1 - y0);
                if width <= TOLERANCE && width < height {
                    let x = (x1 + x0).abs() / 2.0;
                    add((x, y0), (x, y1));
                } else if height <= TOLERANCE && height < width {
                    let y = (y1 + y0).abs() / 2.0;
                    add((x0, y), (x1, y));
                } else {
                    add((x0, y0), (x0, y1));
                    add((x0, y1), (x1, y1));
                    add((x1, y1), (x1, y0));
                    add((x1, y0), (x0, y0));
                }
            }
            DrawingItem::Quad(q) => {
                let (ul, ur, ll, lr) = (point(&q.ul), point(&q.ur), point(&q.ll), point(&q.lr));
                add(ul, ll);
                add(ll, lr);
                add(lr, ur);
                add(ur, ul);
            }
            DrawingItem::Curve(..) => {}
        }
    }
    if let (Some(true), Some(DrawingItem::Line(first, _)), Some(DrawingItem::Line(_, last))) = (drawing.close_path, drawing.items.first(), drawing.items.last()) {
        add(point(last), point(first));
    }
}

fn neighbours(a: &R, b: &R) -> bool {
    let near = |v: f64, from: f64, to: f64| from - TOLERANCE <= v && v <= to + TOLERANCE;
    let touches = |a: &R, b: &R| (near(a.x0, b.x0, b.x1) || near(a.x1, b.x0, b.x1)) && (near(a.y0, b.y0, b.y1) || near(a.y1, b.y0, b.y1));
    touches(a, b) || touches(b, a)
}

/// Borders around groups of touching drawings that contain text.
fn frames(doc: &PyDoc, page: usize, drawings: &[Drawing]) -> Vec<R> {
    let mut known = HashSet::new();
    let mut rects: Vec<R> = drawings.iter()
        .map(|d| R::new(d.rect.x0 as f64, d.rect.y0 as f64, d.rect.x1 as f64, d.rect.y1 as f64))
        .filter(|r| known.insert([r.x0, r.y0, r.x1, r.y1].map(f64::to_bits))).collect();
    rects.sort_by(|a, b| a.y1.total_cmp(&b.y1).then(a.x0.total_cmp(&b.x0)));
    let mut result = Vec::new();
    while !rects.is_empty() {
        let mut frame = rects[0];
        loop {
            let before = rects.len();
            for i in (1..rects.len()).rev() {
                if neighbours(&frame, &rects[i]) {
                    let r = rects.remove(i);
                    frame = R::new(frame.x0.min(r.x0), frame.y0.min(r.y0), frame.x1.max(r.x1), frame.y1.max(r.y1));
                }
            }
            if rects.len() == before { break; }
        }
        if doc.has_text_in(page, &frame) { result.push(frame); }
        rects.remove(0);
    }
    result
}

/// Python 3.12's compensated `sum()`.
fn sum(values: impl Iterator<Item = f64>) -> f64 {
    let (mut total, mut lost) = (0.0f64, 0.0f64);
    for v in values {
        let next = total + v;
        lost += if total.abs() >= v.abs() { (total - next) + v } else { (v - next) + total };
        total = next;
    }
    total + lost
}

/// Move lines within the tolerance of each other to their average position.
fn snap(edges: Vec<Edge>) -> Vec<Edge> {
    let position = |e: &Edge| if e.horizontal { e.top } else { e.x0 };
    let mut sorted = edges;
    // Clusters are formed over the values; inside one, the order is kept.
    let mut values: Vec<f64> = sorted.iter().map(position).collect();
    values.sort_by(f64::total_cmp);
    values.dedup();
    let mut cluster = HashMap::new();
    let mut number = 0;
    for (i, v) in values.iter().enumerate() {
        if i > 0 && *v > values[i - 1] + TOLERANCE { number += 1; }
        cluster.insert(v.to_bits(), number);
    }
    sorted.sort_by_key(|e| cluster[&position(e).to_bits()]);
    let mut result = Vec::with_capacity(sorted.len());
    for group in sorted.chunk_by(|a, b| cluster[&position(a).to_bits()] == cluster[&position(b).to_bits()]) {
        let average = sum(group.iter().map(position)) / group.len() as f64;
        for e in group {
            let (mut e, by) = (*e, average - position(e));
            if e.horizontal { e.top += by; e.bottom += by; } else { e.x0 += by; e.x1 += by; }
            result.push(e);
        }
    }
    result
}

/// Connect lines that continue each other.
fn join(mut edges: Vec<Edge>) -> Vec<Edge> {
    let key = |e: &Edge| if e.horizontal { (e.top, e.x0) } else { (e.x0, e.top) };
    edges.sort_by(|a, b| key(a).0.total_cmp(&key(b).0).then(key(a).1.total_cmp(&key(b).1)));
    let mut joined: Vec<Edge> = Vec::new();
    for e in edges {
        match joined.last_mut() {
            Some(last) if key(last).0 == key(&e).0 && key(&e).1 <= (if e.horizontal { last.x1 } else { last.bottom }) + TOLERANCE => {
                if e.horizontal && e.x1 > last.x1 { last.x1 = e.x1; last.width = e.x1 - last.x0; }
                if !e.horizontal && e.bottom > last.bottom { last.height += e.bottom - last.bottom; last.bottom = e.bottom; }
            }
            _ => joined.push(e),
        }
    }
    joined
}

type Cell = [f64; 4];

fn cells(horizontal: &[Edge], vertical: &[Edge]) -> Vec<Cell> {
    // Lines crossing at a point, by number.
    let mut crossings: HashMap<(u64, u64), (Vec<usize>, Vec<usize>)> = HashMap::new();
    let id = |p: Point| (p.0.to_bits(), p.1.to_bits());
    let mut points: Vec<Point> = Vec::new();
    for (vi, v) in vertical.iter().enumerate() {
        for (hi, h) in horizontal.iter().enumerate() {
            if v.top <= h.top + TOLERANCE && v.bottom >= h.top - TOLERANCE && v.x0 >= h.x0 - TOLERANCE && v.x0 <= h.x1 + TOLERANCE {
                let p = (v.x0, h.top);
                let entry = crossings.entry(id(p)).or_insert_with(|| { points.push(p); Default::default() });
                entry.0.push(vi);
                entry.1.push(hi);
            }
        }
    }
    points.sort_by(|a, b| a.0.total_cmp(&b.0).then(a.1.total_cmp(&b.1)));
    let shares = |a: &[usize], b: &[usize]| a.iter().any(|x| b.contains(x));
    let connected = |a: Point, b: Point| {
        let (Some(p), Some(q)) = (crossings.get(&id(a)), crossings.get(&id(b))) else { return false };
        (a.0 == b.0 && shares(&p.0, &q.0)) || (a.1 == b.1 && shares(&p.1, &q.1))
    };
    let mut columns: HashMap<u64, Vec<Point>> = HashMap::new();
    let mut rows: HashMap<u64, Vec<Point>> = HashMap::new();
    for p in &points {
        columns.entry(p.0.to_bits()).or_default().push(*p);
        rows.entry(p.1.to_bits()).or_default().push(*p);
    }
    points.iter().filter_map(|p| {
        let below = columns[&p.0.to_bits()].iter().filter(|q| q.1 > p.1 && connected(*p, **q));
        let right: Vec<Point> = rows[&p.1.to_bits()].iter().filter(|q| q.0 > p.0 && connected(*p, **q)).copied().collect();
        below.flat_map(|b| right.iter().map(move |r| (*b, *r))).find_map(|(b, r)| {
            let corner = (r.0, b.1);
            (connected(corner, r) && connected(corner, b)).then_some([p.0, p.1, corner.0, corner.1])
        })
    }).collect()
}

/// Group cells that share a corner.
fn groups(mut remaining: Vec<Cell>) -> Vec<Vec<Cell>> {
    let corners = |c: &Cell| [(c[0], c[1]), (c[0], c[3]), (c[2], c[1]), (c[2], c[3])].map(|p| (p.0.to_bits(), p.1.to_bits()));
    let mut result = Vec::new();
    while !remaining.is_empty() {
        let (mut group, mut known): (Vec<Cell>, HashSet<_>) = (Vec::new(), HashSet::new());
        loop {
            let before = group.len();
            remaining.retain(|cell| {
                let touches = group.is_empty() || corners(cell).iter().any(|c| known.contains(c));
                if touches { known.extend(corners(cell)); group.push(*cell); }
                !touches
            });
            if group.len() == before { break; }
        }
        result.push(group);
    }
    result
}

/// Tables of a page, from top to bottom.
pub fn find_tables(doc: &PyDoc, page: usize) -> Vec<Table> {
    let area = doc.rect(page);
    let drawings = doc.drawings(page);
    let mut edges = Vec::new();
    for drawing in &drawings { drawing_edges(drawing, &area, &mut edges); }
    for r in frames(doc, page, &drawings) {
        for (a, b) in [((r.x0, r.y0), (r.x1, r.y0)), ((r.x0, r.y1), (r.x1, r.y1)), ((r.x0, r.y0), (r.x0, r.y1)), ((r.x1, r.y0), (r.x1, r.y1))] {
            edges.extend(edge(a, b, &area));
        }
    }
    let length = |e: &Edge| if e.horizontal { e.width } else { e.height };
    let (horizontal, vertical): (Vec<Edge>, Vec<Edge>) = edges.into_iter().filter(|e| length(e) >= 1.0).partition(|e| e.horizontal);
    let merge = |edges| { let mut edges = join(snap(edges)); edges.retain(|e| length(e) >= TOLERANCE); edges };
    let mut tables: Vec<((f64, f64), Table)> = groups(cells(&merge(horizontal), &merge(vertical))).into_iter().filter_map(|group| {
        let distinct = |side: usize| group.iter().map(|c| c[side].to_bits()).collect::<HashSet<_>>().len();
        let least = |side: usize| group.iter().map(|c| c[side]).fold(f64::INFINITY, f64::min);
        let most = |side: usize| group.iter().map(|c| c[side]).fold(f64::NEG_INFINITY, f64::max);
        let bbox = R::new(least(0), least(1), most(2), most(3));
        if distinct(0) < 2 || distinct(2) < 2 || !doc.has_text_in(page, &bbox) { return None; }
        let first: Vec<&Cell> = group.iter().filter(|c| c[1] == bbox.y0).collect();
        let left = first.iter().map(|c| c[0]).fold(f64::INFINITY, f64::min);
        let title_bottom = first.iter().map(|c| c[3]).fold(f64::NEG_INFINITY, f64::max);
        Some(((bbox.y0, left), Table { bbox, title_bottom }))
    }).collect();
    tables.sort_by(|a, b| a.0.0.total_cmp(&b.0.0).then(a.0.1.total_cmp(&b.0.1)));
    tables.into_iter().map(|(_, table)| table).collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn crossing_lines_become_connected_cells() {
        let page = R::new(0.0, 0.0, 500.0, 500.0);
        let line = |a, b| edge(a, b, &page).unwrap();
        // The middle rule is drawn in two pieces, slightly out of place.
        let rows = vec![line((10.0, 10.0), (110.0, 10.0)), line((10.0, 50.0), (60.0, 50.0)),
                        line((61.0, 51.0), (110.0, 51.0)), line((10.0, 90.0), (110.0, 90.0))];
        let columns = vec![line((10.0, 10.0), (10.0, 90.0)), line((60.0, 10.0), (60.0, 90.0)), line((110.0, 10.0), (110.0, 90.0))];
        let (rows, columns) = (join(snap(rows)), join(snap(columns)));
        assert_eq!((rows.len(), columns.len()), (3, 3));
        let grid = groups(cells(&rows, &columns));
        assert_eq!(grid.len(), 1);
        assert_eq!(grid[0].len(), 4);
    }
}
