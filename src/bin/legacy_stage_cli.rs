//! Compatibility evaluation of TF-IDF + TOC penalties + legacy page alignment.
//! Input text and TOC rows are supplied independently for differential testing.
use std::{env,error::Error};
use notebook_rust::{legacy_align,legacy_tfidf};
fn main() -> Result<(),Box<dyn Error>> {
    let args:Vec<_>=env::args().collect();
    if args.len()!=3 {return Err("usage: legacy_stage_cli <pages.csv> <toc.csv>".into());}
    let mut reader=csv::Reader::from_path(&args[1])?;
    let (mut old,mut new)=(Vec::new(),Vec::new());
    for row in reader.records() {
        let row=row?; let page:usize=row.get(1).ok_or("missing page")?.parse()?;
        let text=row.get(2).ok_or("missing text")?.to_string();
        match row.get(0) {Some("old")=>old.push((page,text)),Some("new")=>new.push((page,text)),_=>return Err("unknown page type".into())}
    }
    if old.is_empty()||new.is_empty(){return Err("no content pages".into());}
    let mut reader=csv::Reader::from_path(&args[2])?;
    let mut toc=Vec::new();
    for row in reader.records() {
        let row=row?;
        toc.push((row[0].parse::<i64>()?,row[1].parse::<i64>()?,row[2].parse::<i64>()?,row[3].parse::<i64>()?));
    }
    let old_docs:Vec<&str>=old.iter().map(|(_,text)|text.as_str()).collect();
    let new_docs:Vec<&str>=new.iter().map(|(_,text)|text.as_str()).collect();
    let cosine=legacy_tfidf::cosine_matrix(&old_docs,&new_docs);
    let mut scores=vec![vec![0.;new.len()];old.len()];
    for (i,(page,_)) in old.iter().enumerate() {
        let section=toc.iter().find(|(start,end,_,_)|*start<=*page as i64 && *page as i64<=*end);
        for (j,(new_page,_)) in new.iter().enumerate() {
            let mut similarity=cosine[i][j];
            if let Some((_,_,start,end))=section {
                if !(*start<=*new_page as i64 && *new_page as i64<=*end) {similarity-=5.0;}
            }
            scores[i][j]=similarity;
        }
    }
    let path=legacy_align::align(&scores)?;
    println!("Old_Page,New_Page,Similarity");
    for (i,&j) in path.iter().enumerate(){println!("{},{},{:.17}",old[i].0,new[j].0,scores[i][j]);}
    Ok(())
}
