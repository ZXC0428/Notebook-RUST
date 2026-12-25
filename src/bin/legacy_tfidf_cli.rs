//! Local validation tool: CSV input has one text document per row.
use std::{env,error::Error};
fn main() -> Result<(),Box<dyn Error>> {
    let args:Vec<_>=env::args().collect();
    if args.len()!=2 {return Err("usage: legacy_tfidf_cli <documents.csv>".into());}
    let mut reader=csv::ReaderBuilder::new().has_headers(false).from_path(&args[1])?;
    let docs=reader.records().map(|r|Ok(r?.get(0).ok_or("missing document")?.to_string())).collect::<Result<Vec<_>,Box<dyn Error>>>()?;
    let docs:Vec<&str>=docs.iter().map(String::as_str).collect();
    for row in notebook_rust::legacy_tfidf::cosine_matrix_fitted(&docs,&docs,&docs) {
        println!("{}",row.iter().map(|v|format!("{v:.17}")).collect::<Vec<_>>().join(","));
    }
    Ok(())
}
