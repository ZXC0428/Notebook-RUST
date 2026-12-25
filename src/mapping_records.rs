use axum::{extract::State,http::{header,HeaderMap,StatusCode},response::{IntoResponse,Response},Json};
use serde::Deserialize;
use uuid::Uuid;
use crate::{auth,database,web_mapping,AppState};

#[derive(Deserialize)]
pub struct NewMapping { old_id:String, new_id:String }
fn valid(id:&str)->bool{id.starts_with("doc")&&(id.len()==11||id.len()==35)&&id[3..].bytes().all(|b|b.is_ascii_hexdigit())}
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
    let root=std::path::PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("tasks");
    let directory=root.join("docMapResult").join(&id);
    let old=root.join("docVersion").join(format!("{}.pdf",input.old_id));let new=root.join("docVersion").join(format!("{}.pdf",input.new_id));
    let task_id=id.clone();let task_dir=directory.clone();let started=std::time::Instant::now();
    let task=tokio::task::spawn_blocking(move||->Result<web_mapping::MappingReport,String>{
        std::fs::create_dir_all(&task_dir).map_err(|e|e.to_string())?;
        let report=web_mapping::run_mapping(old.clone(),new.clone())?;
        web_mapping::write_report_csv(&task_dir.join(format!("{task_id}.csv")),&report)?;
        let inserts=report.inserted_pages.clone();
        let library=std::env::var_os("NOTEBOOK_RUST_PDFIUM_PATH").map(std::path::PathBuf::from).unwrap_or_else(||std::path::PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("vendor/pdfium/bin/pdfium.dll"));
        let pdfium=pdfium_render::prelude::Pdfium::new(pdfium_render::prelude::Pdfium::bind_to_library(library).map_err(|e|e.to_string())?);
        notebook_rust::annotation_transfer::create_template(&new,&inserts,&task_dir.join(format!("{task_id}_template.pdf")),&pdfium).map_err(|e|e.to_string())?;
        // Blank pages and changed pages for the note transfer, like Notebook-Flask's {id}.json.
        let content:Vec<(i64,i64)>=report.rows.iter().filter(|r|r.mode.contains("Local")||r.mode.contains("Global")).filter_map(|r|Some((r.old_page as i64,r.new_page? as i64))).collect();
        let meta=notebook_rust::note_transfer::mapping_meta(&old,&new,&task_dir.join(format!("{task_id}_template.pdf")),&content,meta_names).map_err(|e|e.to_string())?;
        notebook_rust::note_transfer::write_meta(&task_dir.join(format!("{task_id}.json")),&meta).map_err(|e|e.to_string())?;
        Ok(report)
    }).await;
    let report=match task{Ok(Ok(report))=>report,Ok(Err(e))=>{eprintln!("mapping creation: {e}");let _=tokio::fs::remove_dir_all(&directory).await;return (StatusCode::UNPROCESSABLE_ENTITY,"版本比對失敗").into_response()},Err(e)=>{eprintln!("mapping task: {e}");let _=tokio::fs::remove_dir_all(&directory).await;return StatusCode::INTERNAL_SERVER_ERROR.into_response()}};
    let elapsed_ms=started.elapsed().as_millis() as i64;
    let result=async{let mut db=database::connect_test_database().await?;db.simple_query("IF COL_LENGTH('dbo.MappingRecord','RustElapsedMs') IS NULL ALTER TABLE dbo.MappingRecord ADD RustElapsedMs bigint NULL").await.map_err(|e|e.to_string())?;let status=1i32;db.execute("INSERT INTO dbo.MappingRecord (RecordID,OldDocID,NewDocID,Creator,Status,IsPublish,RustElapsedMs) VALUES (@P1,@P2,@P3,@P4,@P5,0,@P6)",&[&id,&input.old_id,&input.new_id,&uid,&status,&elapsed_ms]).await.map_err(|e|e.to_string())?;Ok::<_,String>(())}.await;
    match result{Ok(())=>Json(serde_json::json!({"id":id,"report":report})).into_response(),Err(e)=>{eprintln!("mapping insert: {e}");let _=tokio::fs::remove_dir_all(&directory).await;StatusCode::SERVICE_UNAVAILABLE.into_response()}}
}
