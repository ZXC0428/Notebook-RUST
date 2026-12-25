//! Experimental Pdfium page-text extraction for compatibility measurements.
use pdfium_render::prelude::*;
use std::{env,error::Error,path::Path};
fn main()->Result<(),Box<dyn Error>>{
    let a:Vec<_>=env::args().collect();
    if a.len()!=4{return Err("usage: legacy_pdf_text_cli <input.pdf> <output.csv> <pdfium.dll>".into());}
    if Path::new(&a[2]).exists(){return Err("output already exists".into());}
    let pdfium=Pdfium::new(Pdfium::bind_to_library(&a[3])?);
    let doc=pdfium.load_pdf_from_file(&a[1],None)?;
    let mut writer=csv::Writer::from_path(&a[2])?;
    writer.write_record(["page","content"])?;
    for (i,page) in doc.pages().iter().enumerate(){
        let text=page.text()?; let height=page.height().value;
        let mut result=String::new(); let mut space=false;
        for ch in text.chars().iter(){
            if let Some(c)=ch.unicode_char(){
                if c.is_whitespace(){space=!result.is_empty();continue;}
                if c.is_control(){continue;}
                if let Ok(rect)=ch.loose_bounds(){
                    if rect.bottom().value>=height*0.10 && rect.top().value<=height*0.90 {
                        if space {result.push(' ');}
                        space=false;result.push(c);
                    }
                }
            }
        }
        writer.write_record([(i+1).to_string(),result])?;
    }
    writer.flush()?;
    Ok(())
}
