//! Writes the mapping CSV of two versions, for comparison with Notebook-Flask.
use notebook_rust::mapping::{use_mapping, write_mapping_csv};
use std::{env, error::Error, path::Path, time::Instant};

fn main() -> Result<(), Box<dyn Error>> {
    let args: Vec<_> = env::args().collect();
    if args.len() != 4 { return Err("usage: rust_map_cli <old.pdf> <new.pdf> <output.csv>".into()); }
    let output = Path::new(&args[3]);
    if output.exists() { return Err("output already exists".into()); }
    let started = Instant::now();
    let result = use_mapping(Path::new(&args[1]), Path::new(&args[2]))?;
    write_mapping_csv(output, &result.rows)?;
    eprintln!("{:.1}s, {} inserted blank pages", started.elapsed().as_secs_f64(), result.inserted_pages.len());
    Ok(())
}
