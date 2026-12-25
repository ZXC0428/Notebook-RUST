//! Runs the Rust port of Notebook-Flask's version mapping and dumps every stage
//! (page text, TOC table, mapping CSV) for comparison with the original.
use notebook_rust::mapping::{use_mapping_pdfs, write_mapping_csv, ExtractedPage, PdfText};
use std::{env, error::Error, fs, path::Path, time::Instant};

fn content_json(pages: &[ExtractedPage]) -> serde_json::Value {
    serde_json::Value::Object(pages.iter().filter(|p| !p.content.is_empty())
        .map(|p| (p.page.to_string(), serde_json::Value::String(p.content.clone()))).collect())
}

fn main() -> Result<(), Box<dyn Error>> {
    let args: Vec<_> = env::args().collect();
    if args.len() != 4 { return Err("usage: rust_map_cli <old.pdf> <new.pdf> <output-dir>".into()); }
    let out = Path::new(&args[3]);
    fs::create_dir_all(out)?;
    if out.join("mapping.csv").exists() { return Err("output already exists".into()); }
    let started = Instant::now();
    let old = PdfText::open(Path::new(&args[1]))?;
    let new = PdfText::open(Path::new(&args[2]))?;
    let extracted = started.elapsed();
    let result = use_mapping_pdfs(&old, &new)?;
    let elapsed = started.elapsed();
    write_mapping_csv(&out.join("mapping.csv"), &result.rows)?;
    fs::write(out.join("content_old.json"), serde_json::to_string(&content_json(&old.pages))?)?;
    fs::write(out.join("content_new.json"), serde_json::to_string(&content_json(&new.pages))?)?;
    let plumber = |pdf: &PdfText| serde_json::Value::Object((0..pdf.len().min(40)).map(|i| ((i + 1).to_string(), serde_json::Value::String(pdf.plumber(i).to_string()))).collect());
    fs::write(out.join("plumber_old.json"), serde_json::to_string(&plumber(&old))?)?;
    fs::write(out.join("plumber_new.json"), serde_json::to_string(&plumber(&new))?)?;
    let mut toc = csv::Writer::from_path(out.join("toc.csv"))?;
    toc.write_record(["Old_TOC", "New_TOC", "Similarity", "Status", "Old_Start_Page", "Old_End_Page", "New_Start_Page", "New_End_Page"])?;
    let num = |v: Option<i64>| v.map(|x| x.to_string()).unwrap_or_default();
    for r in &result.toc {
        toc.write_record([r.old_title.clone().unwrap_or_default(), r.new_title.clone().unwrap_or_default(),
            r.similarity.map(|s| format!("{s:?}")).unwrap_or_default(), r.status.as_str().to_owned(),
            num(r.old_start), num(r.old_end), num(r.new_start), num(r.new_end)])?;
    }
    toc.flush()?;
    eprintln!("extract {:.1}s, total {:.1}s, {} TOC rows, {} inserted blank pages",
        extracted.as_secs_f64(), elapsed.as_secs_f64(), result.toc.len(), result.inserted_pages.len());
    Ok(())
}
