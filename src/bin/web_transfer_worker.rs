//! Note transfer worker for the web app: Notebook-Flask's `run_migrate_background`
//! (dynamic template for extra blank pages, then `migrate_all_to_pdf`). The
//! notes to check by hand go to `unsure.json` next to the result.
use std::{env, error::Error, path::Path};

fn main() -> Result<(), Box<dyn Error>> {
    let args: Vec<_> = env::args_os().collect();
    if args.len() != 6 { return Err("Usage: web_transfer_worker <new.pdf> <annotated.pdf> <mapping.csv> <mapping.json|-> <output.pdf>".into()); }
    let new_pdf = Path::new(&args[1]);
    let annotated = Path::new(&args[2]);
    let mapping = Path::new(&args[3]);
    let meta = (args[4] != "-").then(|| Path::new(&args[4])).filter(|p| p.exists());
    let output = Path::new(&args[5]);
    if output.exists() { return Err("Output already exists".into()); }
    let summary = notebook_rust::note_transfer::transfer_note(annotated, new_pdf, mapping, meta, output);
    if let Some(dir) = output.parent() {
        for name in ["Template.pdf", "Mapping.csv"] { let _ = std::fs::remove_file(dir.join(name)); }
    }
    let summary = summary?;
    // Shown on the transfer page; also written when there is nothing to check.
    if let Some(dir) = output.parent() { std::fs::write(dir.join("unsure.json"), serde_json::to_vec(&summary.unsure)?)?; }
    println!("{} {}", summary.copied, summary.relocated);
    Ok(())
}
