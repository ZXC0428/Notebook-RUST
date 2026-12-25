use axum::{extract::{DefaultBodyLimit,Multipart,State},http::{header,HeaderMap,HeaderValue,StatusCode},response::{IntoResponse,Response},routing::post,Router};
use uuid::Uuid;
use crate::{auth,database,AppState};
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
    let root=std::path::PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("tasks");let map_dir=root.join("docMapResult").join(&mapping);let reference=map_dir.join(format!("{mapping}.csv"));let template=map_dir.join(format!("{mapping}_template.pdf"));let new=if template.exists(){template}else{root.join("docVersion").join(format!("{new_id}.pdf"))};let meta=map_dir.join(format!("{mapping}.json"));let meta=if meta.exists(){meta.into_os_string()}else{std::ffi::OsString::from("-")};
    let id=format!("note{}",Uuid::new_v4().simple());let dir=root.join("note").join(&id);let result_name=format!("Move_{filename}");
    if tokio::fs::create_dir_all(&dir).await.is_err(){return err(StatusCode::INTERNAL_SERVER_ERROR,"無法建立轉移工作")}
    let source=dir.join("source.pdf");let target=dir.join(&result_name);let csv=dir.join("mapping.csv");
    if tokio::fs::write(&source,pdf).await.is_err()||tokio::fs::copy(reference,&csv).await.is_err(){let _=tokio::fs::remove_dir_all(&dir).await;return err(StatusCode::NOT_FOUND,"找不到比對檔案")}
    let out=target.clone();let worker=match std::env::current_exe(){Ok(p)=>p.with_file_name(if cfg!(windows){"web_transfer_worker.exe"}else{"web_transfer_worker"}),Err(_)=>return err(StatusCode::INTERNAL_SERVER_ERROR,"無法啟動工作程式")};
    let started=std::time::Instant::now();
    let task=tokio::task::spawn_blocking(move||std::process::Command::new(worker).args([new.as_os_str(),source.as_os_str(),csv.as_os_str(),meta.as_os_str(),out.as_os_str()]).output()).await;
    let output=match task{Ok(Ok(x)) if x.status.success()=>x,_=>{let _=tokio::fs::remove_dir_all(&dir).await;return err(StatusCode::UNPROCESSABLE_ENTITY,"筆記轉移失敗")}};
    let text=String::from_utf8_lossy(&output.stdout);let mut numbers=text.split_whitespace();let copied=numbers.next().unwrap_or("0").to_owned();let relocated=numbers.next().unwrap_or("0").to_owned();let elapsed_ms=started.elapsed().as_millis() as i64;
    let result=async{let mut db=database::connect_test_database().await?;db.simple_query("IF COL_LENGTH('dbo.NoteTransferHistory','RustElapsedMs') IS NULL ALTER TABLE dbo.NoteTransferHistory ADD RustElapsedMs bigint NULL").await.map_err(|e|e.to_string())?;db.execute("INSERT INTO dbo.NoteTransferHistory (TransferID,UserID,MappingID,SourceFileName,ResultName,RustElapsedMs) VALUES (@P1,@P2,@P3,@P4,@P5,@P6)",&[&id,&uid,&mapping,&filename,&result_name,&elapsed_ms]).await.map_err(|e|e.to_string())?;Ok::<_,String>(())}.await;
    if result.is_err(){let _=tokio::fs::remove_dir_all(&dir).await;return err(StatusCode::SERVICE_UNAVAILABLE,"無法儲存轉移紀錄")}
    let bytes=match tokio::fs::read(target).await{Ok(b)=>b,Err(_)=>return err(StatusCode::INTERNAL_SERVER_ERROR,"無法讀取轉移結果")};let _=tokio::fs::remove_file(dir.join("mapping.csv")).await;
    let mut response=Response::new(axum::body::Body::from(bytes));response.headers_mut().insert(header::CONTENT_TYPE,HeaderValue::from_static("application/pdf"));response.headers_mut().insert(header::CONTENT_DISPOSITION,HeaderValue::from_static("attachment; filename=transferred.pdf"));
    for (key,val) in [("x-elapsed-ms",started.elapsed().as_millis().to_string()),("x-copied-annotations",copied),("x-relocated-annotations",relocated)]{if let (Ok(k),Ok(v))=(header::HeaderName::from_bytes(key.as_bytes()),HeaderValue::from_str(&val)){response.headers_mut().insert(k,v);}}response
}
