//! Dump PyMuPDF-style text data of some pages as JSON (parity testing).
use notebook_rust::pymu::{PyDoc, R};
fn r(v: &R) -> [f64; 4] { [v.x0, v.y0, v.x1, v.y1] }
fn main() -> Result<(), Box<dyn std::error::Error>> {
    let args: Vec<String> = std::env::args().collect();
    let doc = PyDoc::open(std::path::Path::new(&args[1]))?;
    let pages: Vec<usize> = args[2].split(',').map(|p| p.parse().unwrap()).collect();
    let needles: Vec<&str> = args.get(3).map(|s| s.split('|').collect()).unwrap_or_default();
    let mut out = serde_json::Map::new();
    for &p in &pages {
        let rect = doc.rect(p);
        let clip = R::new(rect.x1 * 0.2, rect.y1 * 0.3, rect.x1 * 0.8, rect.y1 * 0.6);
        let searches: Vec<_> = needles.iter().map(|n| serde_json::json!([n, doc.search_for(p, n).iter().map(r).collect::<Vec<_>>()])).collect();
        out.insert(p.to_string(), serde_json::json!({
            "text": doc.text(p),
            "clip": doc.text_clip(p, clip),
            "words": doc.words(p).iter().map(|w| serde_json::json!([r(&w.r), w.text])).collect::<Vec<_>>(),
            "sorted": doc.words_sorted(p).iter().map(|w| serde_json::json!([r(&w.r), w.text])).collect::<Vec<_>>(),
            "spans": doc.spans(p).iter().map(|w| serde_json::json!([r(&w.bbox), w.text])).collect::<Vec<_>>(),
            "chars": doc.raw_chars(p).iter().map(|w| serde_json::json!([r(&w.bbox), w.c.to_string()])).collect::<Vec<_>>(),
            "search": searches,
        }));
    }
    println!("{}", serde_json::Value::Object(out));
    Ok(())
}
