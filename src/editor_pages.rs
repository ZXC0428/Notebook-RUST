//! Page-number transformations for notes in the PDF editor.
use serde_json::{Map, Value};

/// Create an edited PDF at a new path; never overwrite the source here.
pub fn write_edited_pdf(input: &std::path::Path, output: &std::path::Path, page: usize, insert: bool) -> Result<usize, String> {
    let mut pdf = mupdf::pdf::PdfDocument::open(input.to_str().ok_or("檔案路徑無效")?).map_err(|e| e.to_string())?;
    let count = pdf.page_count().map_err(|e| e.to_string())? as usize;
    if page == 0 || page > count { return Err("頁碼無效".into()); }
    if insert {
        let bounds = pdf.load_pdf_page(0).map_err(|e|e.to_string())?.bounds().map_err(|e|e.to_string())?;
        let size = mupdf::Size::new(bounds.x1-bounds.x0, bounds.y1-bounds.y0);
        pdf.new_page_at(page as i32, size).map_err(|e|e.to_string())?;
    } else {
        if count <= 1 { return Err("不可刪除最後一頁".into()); }
        pdf.delete_page((page-1) as i32).map_err(|e|e.to_string())?;
    }
    let result = pdf.page_count().map_err(|e|e.to_string())? as usize;
    let path = output.to_str().ok_or("檔案路徑無效")?;
    pdf.save(path).map_err(|e|e.to_string())?;
    Ok(result)
}

/// `page` is one-based, matching the page number shown in the editor.
pub fn shift_notes(notes: &Value, page: usize, insert: bool) -> Result<Value, &'static str> {
    if page == 0 { return Err("頁碼無效"); }
    let input = notes.as_object().ok_or("筆記格式不正確")?;
    let mut output = Map::new();
    for (key, value) in input {
        let index = key.parse::<usize>().map_err(|_| "筆記頁碼無效")?;
        let new_index = if insert {
            if index >= page { index.checked_add(1).ok_or("筆記頁碼無效")? } else { index }
        } else {
            let removed = page - 1;
            if index == removed { continue; }
            if index > removed { index - 1 } else { index }
        };
        if output.insert(new_index.to_string(), value.clone()).is_some() { return Err("筆記頁碼重複"); }
    }
    Ok(Value::Object(output))
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;
    #[test]
    fn inserting_after_page_one_moves_later_notes() {
        assert_eq!(shift_notes(&json!({"0":["first"],"1":["second"]}),1,true).unwrap(),json!({"0":["first"],"2":["second"]}));
    }
    #[test]
    fn deleting_page_two_removes_its_notes_and_moves_later_ones() {
        assert_eq!(shift_notes(&json!({"0":["first"],"1":["removed"],"2":["third"]}),2,false).unwrap(),json!({"0":["first"],"1":["third"]}));
    }
    #[test]
    fn rejects_invalid_page_keys() {
        assert!(shift_notes(&json!({"wrong":[]}),1,true).is_err());
        assert!(shift_notes(&json!({}),0,false).is_err());
    }
    #[test]
    fn inserts_and_deletes_real_pdf_pages_without_changing_source() {
        let dir=std::env::temp_dir().join(format!("notebook-page-test-{}",uuid::Uuid::new_v4()));
        std::fs::create_dir(&dir).unwrap();
        let source=dir.join("source.pdf"); let inserted=dir.join("inserted.pdf"); let removed=dir.join("removed.pdf");
        let mut pdf=mupdf::pdf::PdfDocument::new();
        pdf.new_page(mupdf::Size::A4).unwrap(); pdf.new_page(mupdf::Size::A4).unwrap();
        pdf.save(source.to_str().unwrap()).unwrap(); drop(pdf);
        assert_eq!(write_edited_pdf(&source,&inserted,1,true).unwrap(),3);
        assert_eq!(mupdf::pdf::PdfDocument::open(source.to_str().unwrap()).unwrap().page_count().unwrap(),2);
        assert_eq!(write_edited_pdf(&inserted,&removed,2,false).unwrap(),2);
        assert_eq!(mupdf::pdf::PdfDocument::open(removed.to_str().unwrap()).unwrap().page_count().unwrap(),2);
        std::fs::remove_dir_all(dir).unwrap();
    }
}
