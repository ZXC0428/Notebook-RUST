//! Small local validation interface for the independent compatibility module.
use std::{env,error::Error};
fn main() -> Result<(),Box<dyn Error>> {
    let args:Vec<_>=env::args().collect();
    if args.len()!=2 {return Err("usage: legacy_align_cli <score_matrix.csv>".into());}
    let mut reader=csv::ReaderBuilder::new().has_headers(false).from_path(&args[1])?;
    let rows=reader.records().map(|r| {
        r.map_err(|e|e.to_string())?.iter().map(|x|x.parse::<f64>().map_err(|e|e.to_string())).collect::<Result<Vec<_>,_>>()
    }).collect::<Result<Vec<_>,_>>()?;
    let result=notebook_rust::legacy_align::align(&rows)?;
    println!("{}",result.iter().map(usize::to_string).collect::<Vec<_>>().join(","));
    Ok(())
}
