use axum::{extract::State,http::{header,HeaderMap,StatusCode},response::{IntoResponse,Response},Json};
use serde::Deserialize;
use pdfium_render::prelude::Pdfium;
use std::{path::PathBuf,sync::Mutex};
use uuid::Uuid;
use crate::{auth,database,failure,mapping_diff,task_queue,web_mapping,AppState};

#[derive(Deserialize)]
pub struct NewMapping { old_id:String, new_id:String }
fn valid(id:&str)->bool{id.starts_with("doc")&&(id.len()==11||id.len()==35)&&id[3..].bytes().all(|b|b.is_ascii_hexdigit())}
/// PDFium can be loaded only once in a process, so every comparison shares one copy, one at a time.
fn with_pdfium<T>(work:impl FnOnce(&Pdfium)->Result<T,String>)->Result<T,String>{
    static PDFIUM:Mutex<Option<Pdfium>>=Mutex::new(None);
    let mut shared=PDFIUM.lock().unwrap_or_else(|e|e.into_inner());
    if shared.is_none(){
        let library=std::env::var_os("NOTEBOOK_RUST_PDFIUM_PATH").map(PathBuf::from).unwrap_or_else(||notebook_rust::paths::root().join("vendor/pdfium/bin/pdfium.dll"));
        *shared=Some(Pdfium::new(Pdfium::bind_to_library(library).map_err(|e|e.to_string())?));
    }
    work(shared.as_ref().expect("loaded above"))
}
pub async fn create(State(state):State<AppState>,headers:HeaderMap,Json(input):Json<NewMapping>)->Response{
    let uid=state.session_key.as_deref().and_then(|secret|{let cookie=headers.get(header::COOKIE)?.to_str().ok()?;let now=std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).ok()?.as_secs();auth::session_user_id(cookie,secret,now)});
    let Some(uid)=uid else{return StatusCode::UNAUTHORIZED.into_response()};
    if !valid(&input.old_id)||!valid(&input.new_id)||input.old_id==input.new_id{return (StatusCode::BAD_REQUEST,"請選擇不同的文件版本").into_response()}
    let exists=async{let mut db=database::connect_test_database().await?;let rows=db.query("SELECT ID,FileName,Version FROM dbo.DocVersion WHERE ID=@P1 OR ID=@P2",&[&input.old_id,&input.new_id]).await.map_err(|e|e.to_string())?.into_first_result().await.map_err(|e|e.to_string())?;
        // Notebook-Flask labels the compared files "FileName (vVersion)" in the mapping JSON.
        let names:std::collections::HashMap<String,String>=rows.iter().map(|r|(r.get::<&str,_>("ID").unwrap_or("").to_owned(),format!("{} (v{})",r.get::<&str,_>("FileName").unwrap_or("None"),r.get::<&str,_>("Version").unwrap_or("None")))).collect();Ok::<_,String>(names)}.await;
    let names=match exists{Ok(n) if n.len()==2=>n,Ok(_)=>return (StatusCode::NOT_FOUND,"找不到文件版本").into_response(),Err(_)=>return StatusCode::SERVICE_UNAVAILABLE.into_response()};
    let name_of=|id:&str|names.iter().find(|(k,_)|k.eq_ignore_ascii_case(id)).map(|(_,v)|v.clone()).unwrap_or_else(||format!("{id}.pdf"));let meta_names=(name_of(&input.old_id),name_of(&input.new_id));
    let id=format!("map{}",Uuid::new_v4().simple());
    let payload=serde_json::json!({"old_id":input.old_id,"new_id":input.new_id,"old_name":meta_names.0,"new_name":meta_names.1}).to_string();
    let result=async{let mut db=database::connect_test_database().await?;db.execute("SET XACT_ABORT ON; BEGIN TRANSACTION; INSERT INTO dbo.MappingRecord (RecordID,OldDocID,NewDocID,Creator,Status,IsPublish) VALUES (@P1,@P2,@P3,@P4,0,0); INSERT INTO dbo.BackgroundTasks (TaskID,TaskType,UserID,Status,PayloadJson) VALUES (@P1,'mapping',@P4,'QUEUED',@P5); COMMIT TRANSACTION",&[&id,&input.old_id,&input.new_id,&uid,&payload]).await.map_err(|e|e.to_string())?;Ok::<_,String>(())}.await;
    match result{Ok(())=>{task_queue::wake();Json(serde_json::json!({"id":id})).into_response()},Err(e)=>{eprintln!("mapping insert: {e}");StatusCode::SERVICE_UNAVAILABLE.into_response()}}
}

/// Do a queued comparison. Its record stays unfinished when this fails.
pub async fn process(id:&str,payload:&serde_json::Value)->Result<(),String>{
    let directory=notebook_rust::paths::root().join("tasks/docMapResult").join(id);
    let result=compare(id,payload,directory.clone()).await;
    // Also when the record was deleted in the meantime.
    if !matches!(result,Ok(true)){let _=tokio::fs::remove_dir_all(&directory).await;}
    result.map(|_|())
}

async fn compare(id:&str,payload:&serde_json::Value,directory:PathBuf)->Result<bool,String>{
    let text=|key:&str|payload[key].as_str().map(str::to_owned).ok_or_else(||format!("{key} is missing"));
    let (old_id,new_id)=(text("old_id")?,text("new_id")?);let meta_names=(text("old_name")?,text("new_name")?);
    if !valid(&old_id)||!valid(&new_id){return Err("invalid document".into())}
    let root=notebook_rust::paths::root().join("tasks/docVersion");
    let old=root.join(format!("{old_id}.pdf"));let new=root.join(format!("{new_id}.pdf"));
    let task_id=id.to_owned();let task_dir=directory;let started=std::time::Instant::now();
    tokio::task::spawn_blocking(move||->Result<(),String>{
        failure::check_pdf("舊版",&old)?;failure::check_pdf("新版",&new)?;
        std::fs::create_dir_all(&task_dir).map_err(|e|e.to_string())?;
        let report=web_mapping::run_mapping(old.clone(),new.clone())?;
        web_mapping::write_report_csv(&task_dir.join(format!("{task_id}.csv")),&report)?;
        let inserts=report.inserted_pages.clone();
        let template=task_dir.join(format!("{task_id}_template.pdf"));
        with_pdfium(|pdfium|notebook_rust::annotation_transfer::create_template(&new,&inserts,&template,pdfium).map_err(|e|e.to_string()))?;
        // Blank pages and changed pages for the note transfer, like Notebook-Flask's {id}.json.
        let content:Vec<(i64,i64)>=report.rows.iter().filter(|r|r.mode.contains("Local")||r.mode.contains("Global")).filter_map(|r|Some((r.old_page as i64,r.new_page? as i64))).collect();
        let meta=notebook_rust::note_transfer::mapping_meta(&old,&new,&task_dir.join(format!("{task_id}_template.pdf")),&content,meta_names).map_err(|e|e.to_string())?;
        notebook_rust::note_transfer::write_meta(&task_dir.join(format!("{task_id}.json")),&meta).map_err(|e|e.to_string())?;
        Ok(())
    }).await.map_err(|e|e.to_string())??;
    // The mapping itself stays usable when the difference report fails; the page tries again.
    if let Err(e)=mapping_diff::report(id,&old_id,&new_id).await{eprintln!("mapping diff {id}: {e}");}
    let elapsed_ms=started.elapsed().as_millis() as i64;
    let mut db=database::connect_test_database().await?;
    db.simple_query("IF COL_LENGTH('dbo.MappingRecord','RustElapsedMs') IS NULL ALTER TABLE dbo.MappingRecord ADD RustElapsedMs bigint NULL").await.map_err(|e|e.to_string())?;
    // A finished comparison is published at once, like Notebook-Flask.
    let updated=db.execute("UPDATE dbo.MappingRecord SET Status=1,IsPublish=1,RustElapsedMs=@P1 WHERE RecordID=@P2",&[&elapsed_ms,&id]).await.map_err(|e|e.to_string())?;
    Ok(updated.total()>0)
}

#[cfg(test)]
mod tests{
    use super::with_pdfium;
    use pdfium_render::prelude::PdfPagePaperSize;

    #[test]
    fn templates_can_be_made_again_and_at_the_same_time(){
        let folder=std::env::temp_dir().join(format!("notebook-rust-{}",uuid::Uuid::new_v4().simple()));
        std::fs::create_dir_all(&folder).unwrap();
        let source=folder.join("source.pdf");
        with_pdfium(|pdfium|{let mut doc=pdfium.create_new_pdf().map_err(|e|e.to_string())?;doc.pages_mut().create_page_at_end(PdfPagePaperSize::a4()).map_err(|e|e.to_string())?;doc.save_to_file(&source).map_err(|e|e.to_string())}).unwrap();
        let make=|n:usize|{let output=folder.join(format!("{n}.pdf"));with_pdfium(|pdfium|notebook_rust::annotation_transfer::create_template(&source,&[1],&output,pdfium).map_err(|e|e.to_string())).unwrap();assert!(output.exists());};
        make(0);make(1);
        std::thread::scope(|scope|for n in 2..6{let make=&make;scope.spawn(move||make(n));});
        std::fs::remove_dir_all(&folder).unwrap();
    }
}
