//! Extract handbook page text with the MuPDF engine used by PyMuPDF.
use mupdf::{Document, TextPageFlags, text_page::TextBlockType};
use std::{env, error::Error, path::Path};

fn main() -> Result<(), Box<dyn Error>> {
    let args: Vec<_> = env::args().collect();
    if args.len() != 3 { return Err("usage: mupdf_text_cli <input.pdf> <output.csv>".into()); }
    if Path::new(&args[2]).exists() { return Err("output already exists".into()); }
    let document = Document::open(&args[1])?;
    let mut writer = csv::Writer::from_path(&args[2])?;
    writer.write_record(["page", "content"])?;
    for (page_index, page) in document.pages()?.enumerate() {
        let page = page?;
        let bounds = page.bounds()?;
        let clip_top = bounds.y0 + bounds.height() * 0.1;
        let clip_bottom = bounds.y1 - bounds.height() * 0.1;
        let flags = TextPageFlags::PRESERVE_LIGATURES | TextPageFlags::PRESERVE_WHITESPACE;
        let text_page = page.to_text_page(flags)?;
        let mut lines = Vec::new();
        for block in text_page.blocks() {
            if block.r#type() != TextBlockType::Text { continue; }
            for line in block.lines() {
                let rect = line.bounds();
                if rect.y1 <= clip_top || rect.y0 >= clip_bottom { continue; }
                let text: String = line.chars().filter_map(|ch| ch.char()).collect();
                if !text.trim().is_empty() { lines.push(text); }
            }
        }
        let normalized = lines.join(" ").split_whitespace().collect::<Vec<_>>().join(" ");
        writer.write_record([(page_index + 1).to_string(), normalized])?;
    }
    writer.flush()?;
    Ok(())
}
