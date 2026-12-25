//! Compare Pdfium's native bounded-text extraction against character filtering.
use pdfium_render::prelude::*;
use std::{env, error::Error, path::Path};

fn main() -> Result<(), Box<dyn Error>> {
    let args: Vec<_> = env::args().collect();
    if args.len() != 4 { return Err("usage: pdfium_clip_cli <input.pdf> <output.csv> <pdfium.dll>".into()); }
    if Path::new(&args[2]).exists() { return Err("output already exists".into()); }
    let pdfium = Pdfium::new(Pdfium::bind_to_library(&args[3])?);
    let doc = pdfium.load_pdf_from_file(&args[1], None)?;
    let mut writer = csv::Writer::from_path(&args[2])?;
    writer.write_record(["page", "content"])?;
    for (i, page) in doc.pages().iter().enumerate() {
        let width = page.width().value;
        let height = page.height().value;
        let clip = PdfRect::new_from_values(height * 0.1, 0.0, height * 0.9, width);
        let text = page.text()?.inside_rect(clip);
        let normalized = text.split_whitespace().collect::<Vec<_>>().join(" ");
        writer.write_record([(i + 1).to_string(), normalized])?;
    }
    writer.flush()?;
    Ok(())
}
