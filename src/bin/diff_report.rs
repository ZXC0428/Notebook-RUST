//! Compare two PDFs from the command line:
//! `diff_report OLD.pdf NEW.pdf OUTPUT_FOLDER` writes report.json, old.pdf and new.pdf.
use std::path::Path;
fn main() -> Result<(), Box<dyn std::error::Error>> {
    let args: Vec<String> = std::env::args().collect();
    let [_, old, new, folder] = &args[..] else { return Err("usage: diff_report OLD.pdf NEW.pdf OUTPUT_FOLDER".into()) };
    let folder = Path::new(folder);
    std::fs::create_dir_all(folder)?;
    let start = std::time::Instant::now();
    let report = notebook_rust::diff::compare(Path::new(old), Path::new(new), &folder.join("report.json"), &folder.join("old.pdf"), &folder.join("new.pdf"))?;
    println!("{} differences in {:.1}s", report.changes.len(), start.elapsed().as_secs_f64());
    Ok(())
}
