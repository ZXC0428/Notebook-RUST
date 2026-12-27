use axum::{extract::{DefaultBodyLimit,Multipart,State},http::{header,HeaderMap,StatusCode},response::{IntoResponse,Response},routing::post,Router};
use std::path::PathBuf;
use uuid::Uuid;
use crate::{auth,database,task_queue,AppState};
fn err(status:StatusCode,message:&str)->Response{(status,axum::Json(serde_json::json!({"message":message}))).into_response()}
pub fn routes()->Router<AppState>{Router::new().route("/api/transfers/run",post(run).layer(DefaultBodyLimit::max(257*1024*1024)))}
async fn run(State(state):State<AppState>,headers:HeaderMap,mut form:Multipart)->Response{
    let uid=state.session_key.as_deref().and_then(|secret|{let cookie=headers.get(header::COOKIE)?.to_str().ok()?;let now=std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).ok()?.as_secs();auth::session_user_id(cookie,secret,now)});
    let Some(uid)=uid else{return err(StatusCode::UNAUTHORIZED,"請先登入")};
    let mut mapping=String::new();let mut filename=String::new();let mut pdf=None;
    loop{let field=match form.next_field().await{Ok(Some(f))=>f,Ok(None)=>break,Err(_)=>return err(StatusCode::BAD_REQUEST,"讀取上傳資料失敗")};match field.name().unwrap_or(""){"mapping_id"=>mapping=field.text().await.unwrap_or_default(),"pdf"=>{if pdf.is_some(){return err(StatusCode::BAD_REQUEST,"只能上傳一份 PDF")};filename=field.file_name().unwrap_or("").rsplit(['/', '\\']).next().unwrap_or("").to_owned();pdf=field.bytes().await.ok().map(|v|v.to_vec())},_=>{}}}
    let Some(suffix)=mapping.strip_prefix("map") else{return err(StatusCode::BAD_REQUEST,"請選擇版本比對紀錄")};if !matches!(suffix.len(),8|32)||!suffix.bytes().all(|b|b.is_ascii_hexdigit()){return err(StatusCode::BAD_REQUEST,"比對紀錄無效")}
    let Some(pdf)=pdf else{return err(StatusCode::BAD_REQUEST,"請選擇含筆記的 PDF")};if filename.is_empty()||filename.chars().count()>500||filename.chars().any(|c|c.is_control()||"<>:\"|?*".contains(c))||!filename.to_ascii_lowercase().ends_with(".pdf")||pdf.len()>256*1024*1024||!pdf.starts_with(b"%PDF-"){return err(StatusCode::BAD_REQUEST,"PDF 或檔名格式不正確")}
    let version=async{let mut db=database::connect_test_database().await?;let rows=db.query("SELECT NewDocID FROM dbo.MappingRecord WHERE RecordID=@P1 AND IsPublish=1 AND Status=1",&[&mapping]).await.map_err(|e|e.to_string())?.into_first_result().await.map_err(|e|e.to_string())?;Ok::<_,String>(rows.first().and_then(|r|r.get::<&str,_>(0)).map(str::to_owned))}.await;
    let new_id=match version{Ok(Some(id))=>id,Ok(None)=>return err(StatusCode::NOT_FOUND,"找不到已發布的比對紀錄"),Err(_)=>return err(StatusCode::SERVICE_UNAVAILABLE,"資料庫無法使用")};
    if !new_id.starts_with("doc")||!matches!(new_id.len(),11|35)||!new_id[3..].bytes().all(|b|b.is_ascii_hexdigit()){return err(StatusCode::BAD_REQUEST,"版本資料無效")}
    let id=format!("note{}",Uuid::new_v4().simple());let dir=folder(&id);
    if tokio::fs::create_dir_all(&dir).await.is_err()||tokio::fs::write(dir.join("source.pdf"),pdf).await.is_err(){let _=tokio::fs::remove_dir_all(&dir).await;return err(StatusCode::INTERNAL_SERVER_ERROR,"無法儲存上傳的 PDF")}
    let payload=serde_json::json!({"mapping_id":mapping,"new_id":new_id,"file_name":filename}).to_string();
    let result=async{let mut db=database::connect_test_database().await?;db.execute("SET XACT_ABORT ON; BEGIN TRANSACTION; INSERT INTO dbo.NoteTransferHistory (TransferID,UserID,MappingID,SourceFileName,ResultName) VALUES (@P1,@P2,@P3,@P4,'QUEUED'); INSERT INTO dbo.BackgroundTasks (TaskID,TaskType,UserID,Status,PayloadJson) VALUES (@P1,'migration',@P2,'QUEUED',@P5); COMMIT TRANSACTION",&[&id,&uid,&mapping,&filename,&payload]).await.map_err(|e|e.to_string())?;Ok::<_,String>(())}.await;
    if let Err(e)=result{eprintln!("transfer insert: {e}");let _=tokio::fs::remove_dir_all(&dir).await;return err(StatusCode::SERVICE_UNAVAILABLE,"無法儲存轉移紀錄")}
    task_queue::wake();
    (axum::Extension(crate::audit::Files(filename)),axum::Json(serde_json::json!({"id":id}))).into_response()
}

fn folder(id:&str)->PathBuf{PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("tasks/note").join(id)}

/// Do a queued transfer. The uploaded PDF stays next to the result.
pub async fn process(id:&str,payload:&serde_json::Value)->Result<(),String>{
    let result=transfer(id,payload).await;
    // The record was deleted in the meantime.
    if matches!(result,Ok(false)){let _=tokio::fs::remove_dir_all(folder(id)).await;}
    result.map(|_|())
}

async fn transfer(id:&str,payload:&serde_json::Value)->Result<bool,String>{
    let text=|key:&str|payload[key].as_str().map(str::to_owned).ok_or_else(||format!("{key} is missing"));
    let (mapping,new_id,filename)=(text("mapping_id")?,text("new_id")?,text("file_name")?);
    let root=PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("tasks");let map_dir=root.join("docMapResult").join(&mapping);
    let template=map_dir.join(format!("{mapping}_template.pdf"));let new=if template.exists(){template}else{root.join("docVersion").join(format!("{new_id}.pdf"))};
    let meta=map_dir.join(format!("{mapping}.json"));let meta=if meta.exists(){meta.into_os_string()}else{std::ffi::OsString::from("-")};
    let dir=folder(id);let source=dir.join("source.pdf");let csv=dir.join("mapping.csv");
    let result_name=format!("Move_{filename}");let target=dir.join(&result_name);
    tokio::fs::copy(map_dir.join(format!("{mapping}.csv")),&csv).await.map_err(|e|format!("mapping file: {e}"))?;
    // Left behind when the server was closed during an earlier attempt.
    let _=tokio::fs::remove_file(&target).await;
    let worker=std::env::current_exe().map_err(|e|e.to_string())?.with_file_name(if cfg!(windows){"web_transfer_worker.exe"}else{"web_transfer_worker"});
    let started=std::time::Instant::now();
    let output=tokio::process::Command::new(worker).args([new.as_os_str(),source.as_os_str(),csv.as_os_str(),meta.as_os_str(),target.as_os_str()]).output().await.map_err(|e|format!("web_transfer_worker: {e}"))?;
    if !output.status.success(){return Err(format!("web_transfer_worker: {}",String::from_utf8_lossy(&output.stderr).trim()))}
    let elapsed_ms=started.elapsed().as_millis() as i64;let _=tokio::fs::remove_file(csv).await;
    let mut db=database::connect_test_database().await?;
    db.simple_query("IF COL_LENGTH('dbo.NoteTransferHistory','RustElapsedMs') IS NULL ALTER TABLE dbo.NoteTransferHistory ADD RustElapsedMs bigint NULL").await.map_err(|e|e.to_string())?;
    let updated=db.execute("UPDATE dbo.NoteTransferHistory SET ResultName=@P1,RustElapsedMs=@P2 WHERE TransferID=@P3",&[&result_name,&elapsed_ms,&id]).await.map_err(|e|e.to_string())?;
    Ok(updated.total()>0)
}
