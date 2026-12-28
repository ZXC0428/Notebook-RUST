//! `note_transfer_cli meta <old.pdf> <new.pdf> <template.pdf> <mapping.csv> <out.json>`
//! `note_transfer_cli transfer <note.pdf> <new.pdf> <mapping.csv> <mapping.json|-> <out.pdf>`
use notebook_rust::note_transfer;
use std::path::Path;
fn main() -> Result<(), Box<dyn std::error::Error>> {
    let a: Vec<String> = std::env::args().collect();
    let t = std::time::Instant::now();
    match a.get(1).map(String::as_str) {
        Some("meta") if a.len() == 7 => {
            let mut content = Vec::new();
            let mut r = csv::Reader::from_path(&a[5])?;
            for row in r.records() {
                let row = row?;
                let mode = row.get(3).unwrap_or("");
                if (mode.contains("Local") || mode.contains("Global")) && !row.get(1).unwrap_or("").is_empty() {
                    content.push((row[0].parse::<f64>()? as i64, row[1].parse::<f64>()? as i64));
                }
            }
            let meta = note_transfer::mapping_meta(Path::new(&a[2]), Path::new(&a[3]), Path::new(&a[4]), &content, (String::new(), String::new()))?;
            note_transfer::write_meta(Path::new(&a[6]), &meta)?;
        }
        Some("transfer") if a.len() == 7 => {
            let json = (a[5] != "-").then(|| Path::new(&a[5]));
            let s = note_transfer::transfer_note(Path::new(&a[2]), Path::new(&a[3]), Path::new(&a[4]), json, Path::new(&a[6]))?;
            println!("{} {}", s.copied, s.relocated);
            for n in &s.unsure { println!("unsure: page {} -> {} {} {}", n.page, n.new_page, n.kind, n.text); }
        }
        _ => return Err("usage: note_transfer_cli meta|transfer ...".into()),
    }
    eprintln!("{:.2}s", t.elapsed().as_secs_f64());
    Ok(())
}
