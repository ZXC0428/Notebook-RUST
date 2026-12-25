//! `migrate_cli <old.pdf> <new.pdf> <mapping.csv> <out.pdf> [diff_pages comma list]`
fn main() {
    let a: Vec<String> = std::env::args().collect();
    if a.len() < 5 { eprintln!("usage: migrate_cli <old.pdf> <new.pdf> <mapping.csv> <out.pdf> [diff_pages]"); std::process::exit(2); }
    let diff: Vec<i64> = a.get(5).map(|s| s.split(',').filter_map(|x| x.trim().parse().ok()).collect()).unwrap_or_default();
    let t = std::time::Instant::now();
    match notebook_rust::migrate::migrate_all_to_pdf(a[1].as_ref(), a[2].as_ref(), a[3].as_ref(), a[4].as_ref(), &diff) {
        Ok(s) => println!("copied {} relocated {} in {:.2}s", s.copied, s.relocated, t.elapsed().as_secs_f64()),
        Err(e) => { eprintln!("error: {e}"); std::process::exit(1); }
    }
}
