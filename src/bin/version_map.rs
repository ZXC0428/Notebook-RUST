//! Experimental content-based version mapping; no document-specific rules.
use pdfium_render::prelude::*;
use std::{collections::{HashMap, HashSet}, env, error::Error, path::Path};

fn pages(doc: &PdfDocument<'_>) -> Result<Vec<String>,Box<dyn Error>> {
    let mut out=Vec::new();
    for page in doc.pages().iter() {
        let height=page.height().value;
        let text=page.text()?;
        let mut s=String::new();
        for ch in text.chars().iter() {
            if let (Some(c),Ok(bounds))=(ch.unicode_char(),ch.loose_bounds()) {
                let y=bounds.bottom().value;
                if y>=height*0.10 && y<=height*0.90 && !c.is_whitespace() && !c.is_control() {
                    s.extend(c.to_lowercase());
                }
            }
        }
        out.push(s);
    }
    Ok(out)
}

fn trigrams(text: &str) -> HashMap<String,f64> {
    let chars: Vec<char>=text.chars().filter(|c|c.is_alphanumeric()).collect();
    let mut counts=HashMap::new();
    for w in chars.windows(3) { *counts.entry(w.iter().collect()).or_insert(0.)+=1.; }
    counts
}

fn match_pages(old:&[String],new:&[String]) -> Vec<(usize,usize,f64)> {
    let o:Vec<_>=old.iter().enumerate().filter(|(_,s)|!s.is_empty()).map(|(i,s)|(i+1,trigrams(s))).collect();
    let n:Vec<_>=new.iter().enumerate().filter(|(_,s)|!s.is_empty()).map(|(i,s)|(i+1,trigrams(s))).collect();
    if o.is_empty() || n.is_empty() { return Vec::new(); }
    let mut df:HashMap<String,usize>=HashMap::new();
    for (_,v) in o.iter().chain(n.iter()) { for k in v.keys() { *df.entry(k.clone()).or_default()+=1; } }
    let count=(o.len()+n.len()) as f64;
    let vector=|v:&HashMap<String,f64>| -> HashMap<String,f64> {
        let mut v:HashMap<_,_>=v.iter().map(|(k,x)|(k.clone(),x*((1.+count)/(1.+df[k] as f64)).ln().add(1.))).collect();
        let norm=v.values().map(|x|x*x).sum::<f64>().sqrt();
        if norm>0. { for x in v.values_mut() { *x/=norm; } }
        v
    };
    let a:Vec<_>=o.iter().map(|(_,v)|vector(v)).collect(); let b:Vec<_>=n.iter().map(|(_,v)|vector(v)).collect();
    let (rows,cols)=(o.len(),n.len());
    let mut score=vec![vec![0.;cols];rows];
    for i in 0..rows { for j in 0..cols { score[i][j]=a[i].iter().map(|(k,x)|x*b[j].get(k).copied().unwrap_or(0.)).sum(); } }
    // A page can be absent from the new edition. The previous implementation
    // forced every page onto a new page, causing long runs of unrelated pages
    // to collapse onto the same target. A match must earn its place relative
    // to an unmatched page; no input-specific page numbers are used.
    const MIN_MATCH: f64 = 0.30;
    let mut dp=vec![vec![0.;cols];rows+1];
    let mut parent=vec![vec![0usize;cols];rows+1];
    let mut matched=vec![vec![false;cols];rows+1];
    for i in 1..=rows {
        let (mut prefix,mut prefix_index)=(f64::NEG_INFINITY,0usize);
        for j in 0..cols {
            let (mut best,mut idx)=(dp[i-1][j]-0.05,j);
            if j>=1 && dp[i-1][j-1]>best {best=dp[i-1][j-1];idx=j-1;}
            if j>=2 {
                let v=dp[i-1][j-2]+0.2*(j-2) as f64;
                if v>prefix {prefix=v;prefix_index=j-2;}
                let v=prefix-0.2*j as f64+0.2;
                if v>best {best=v;idx=prefix_index;}
            }
            let take=best+score[i-1][j]-MIN_MATCH;
            if take>dp[i-1][j] {
                dp[i][j]=take; parent[i][j]=idx; matched[i][j]=true;
            } else {
                dp[i][j]=dp[i-1][j]; parent[i][j]=j;
            }
        }
    }
    let mut j=(0..cols).max_by(|x,y|dp[rows][*x].total_cmp(&dp[rows][*y])).unwrap();
    let mut out=Vec::new();
    for i in (1..=rows).rev() {if matched[i][j] {out.push((o[i-1].0,n[j].0,score[i-1][j]));} j=parent[i][j];}
    out.reverse();out
}
use std::ops::Add;

#[cfg(test)]
mod tests {
    use super::match_pages;
    #[test]
    fn deleted_content_is_not_forced_onto_an_unrelated_page() {
        let old=vec!["applemangobananapears".into(),"whalesealotterwalrus".into(),"carrotpumpkinradish".into()];
        let new=vec!["applemangobananapears".into(),"carrotpumpkinradish".into()];
        let matches=match_pages(&old,&new);
        assert_eq!(matches.iter().map(|(a,b,_)|(*a,*b)).collect::<Vec<_>>(),vec![(1,1),(3,2)]);
    }
    #[test]
    fn inserted_target_page_does_not_shift_all_following_matches() {
        let old=vec!["alphamangopearplum".into(),"betacarrotcelery".into(),"gammamoonplanet".into()];
        let new=vec!["alphamangopearplum".into(),"unrelatedinserted".into(),"betacarrotcelery".into(),"gammamoonplanet".into()];
        let matches=match_pages(&old,&new);
        assert_eq!(matches.iter().map(|(a,b,_)|(*a,*b)).collect::<Vec<_>>(),vec![(1,1),(2,3),(3,4)]);
    }
}

fn main() -> Result<(),Box<dyn Error>> {
    let a:Vec<String>=env::args().collect();
    if a.len()!=6 {return Err("Usage: version_map <old.pdf> <new.pdf> <output.csv> <template.pdf> <pdfium.dll>".into());}
    if Path::new(&a[3]).exists()||Path::new(&a[4]).exists() {return Err("Output exists; refusing overwrite".into());}
    let pdfium=Pdfium::new(Pdfium::bind_to_library(&a[5])?);
    let old_doc=pdfium.load_pdf_from_file(&a[1],None)?;
    let mut new_doc=pdfium.load_pdf_from_file(&a[2],None)?;
    let old=pages(&old_doc)?; let new=pages(&new_doc)?;
    let content=match_pages(&old,&new);
    if content.is_empty() {return Err("No extractable text to align; OCR may be required".into());}
    let old_blank:Vec<i64>=old.iter().enumerate().filter(|(_,s)|s.is_empty()).map(|(i,_)|(i+1) as i64).collect();
    let new_blank:Vec<i64>=new.iter().enumerate().filter(|(_,s)|s.is_empty()).map(|(i,_)|(i+1) as i64).collect();
    let m:Vec<_>=content.iter().map(|(a,b,_)|(*a as i64,*b as i64)).collect();
    let (matched,inserts,shifts)=notebook_rust::plan_blank_pages(&old_blank,&new_blank,&m,new.len() as i64);
    let shifts:HashMap<_,_>=shifts.into_iter().collect();
    let matches:HashMap<_,_>=matched.into_iter().collect();
    let mut sorted=inserts.clone(); sorted.sort_by_key(|x|std::cmp::Reverse(x.1));
    for (_,after) in sorted {
        let index=usize::try_from(after.max(0))?.min(new_doc.pages().len() as usize);
        let reference=index.saturating_sub(1).min(new_doc.pages().len() as usize-1);
        let page=new_doc.pages().get(reference as i32)?;
        let size=PdfPagePaperSize::new_custom(page.width(),page.height());
        drop(page);
        new_doc.pages_mut().create_page_at_index(size,index as i32)?;
    }
    new_doc.save_to_file(&a[4])?;
    let contents:HashMap<_,_>=content.iter().map(|(x,y,s)|(*x as i64,(*y as i64,*s))).collect();
    let blanks:HashSet<_>=old_blank.into_iter().collect();
    let mut writer=csv::Writer::from_path(&a[3])?;
    writer.write_record(["Old_Page","New_Page","Similarity","Mode","Confidence","Note"])?;
    for old_page in 1..=old.len() as i64 {
        let (new_page,sim,mode,note)=if let Some((np,sim))=contents.get(&old_page) {
            (shifts.get(np).copied().unwrap_or(*np),*sim,"Global","")
        } else if let Some(np)=matches.get(&old_page) {
            (shifts.get(np).copied().unwrap_or(*np),1.,"Blank Page Match","Blank Page")
        } else if blanks.contains(&old_page) {
            let after=inserts.iter().find(|x|x.0==old_page).ok_or("Missing blank insertion")?.1;
            let prior=inserts.iter().filter(|x|x.1<after).count() as i64;
            let rank=inserts.iter().filter(|x|x.1==after && x.0<old_page).count() as i64;
            (after+prior+rank+1,1.,"Blank Page Inserted","Blank Page Added")
        } else {
            writer.write_record([old_page.to_string(),String::new(),"0".into(),"Unmatched".into(),"Low".into(),"No sufficiently similar page; review required".into()])?;
            continue;
        };
        let confidence=if sim>=0.8 {"High"} else if sim>=0.5 {"Medium"} else {"Low"};
        writer.write_record([old_page.to_string(),new_page.to_string(),format!("{sim:.4}"),mode.into(),confidence.into(),note.into()])?;
    }
    writer.flush()?;
    println!("Matched {} of {} old pages; {} require review; inserted {} blank pages",contents.len()+blanks.len(),old.len(),old.len()-contents.len()-blanks.len(),inserts.len());
    Ok(())
}
