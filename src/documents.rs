use axum::{extract::{DefaultBodyLimit, Multipart, Path, State}, http::{header, HeaderMap, StatusCode}, response::{IntoResponse, Response}, routing::post, Json, Router};
use crate::{auth,database,AppState};
use uuid::Uuid;

fn user(state:&AppState,headers:&HeaderMap)->Option<Uuid>{let secret=state.session_key.as_deref()?;let cookie=headers.get(header::COOKIE)?.to_str().ok()?;let now=std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).ok()?.as_secs();auth::session_user_id(cookie,secret,now)}
fn error(status:StatusCode,msg:&str)->Response{(status,Json(serde_json::json!({"success":false,"message":msg}))).into_response()}
fn folder()->std::path::PathBuf{std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("tasks/uploads")}
pub fn routes()->Router<AppState>{Router::new().route("/api/documents",post(upload).layer(DefaultBodyLimit::max(257*1024*1024))).route("/api/documents/{id}",axum::routing::get(download).delete(delete)).route("/api/documents/{id}/toc",axum::routing::get(analyze_toc)).route("/api/documents/{id}/insert-page",post(insert_page).layer(DefaultBodyLimit::max(64*1024*1024))).route("/api/documents/{id}/notes",axum::routing::get(get_notes).put(save_notes).layer(DefaultBodyLimit::max(64*1024*1024)))}
async fn owned(id:&str,uid:Uuid)->Result<bool,String>{let mut db=database::connect_test_database().await?;let rows=db.query("SELECT DocID FROM dbo.Documents WHERE DocID=@P1 AND User_ID=@P2",&[&id,&uid]).await.map_err(|e|e.to_string())?.into_first_result().await.map_err(|e|e.to_string())?;Ok(!rows.is_empty())}
async fn analyze_toc(State(state):State<AppState>,headers:HeaderMap,Path(id):Path<String>)->Response{
    let Some(uid)=user(&state,&headers) else{return error(StatusCode::UNAUTHORIZED,"請先登入")};
    if Uuid::parse_str(&id).is_err(){return error(StatusCode::NOT_FOUND,"找不到文件")}
    match owned(&id,uid).await{Ok(true)=>{},Ok(false)=>return error(StatusCode::NOT_FOUND,"找不到文件"),Err(_)=>return error(StatusCode::SERVICE_UNAVAILABLE,"讀取文件失敗")}
    let path=folder().join(format!("{id}.pdf"));
    let result=tokio::task::spawn_blocking(move||->Result<serde_json::Value,String>{
        let pdf=notebook_rust::mapping::PdfText::open(&path).map_err(|e|e.to_string())?;
        let re=regex::Regex::new(r"(?m)^(.*?)\s+(\d+)\s*$").map_err(|e|e.to_string())?;
        let pages:Vec<usize>=(0..pdf.len().min(15)).filter(|&i|re.captures_iter(&pdf.plumber(i)).count()>3).collect();
        let mut entries=Vec::new();
        for &p in &pages { let text=pdf.plumber(p); for cap in re.captures_iter(&text){let title=cap[1].trim().trim_end_matches(['.','．','。']).trim().to_owned();if title.chars().count()>1 {if let Ok(page)=cap[2].parse::<i64>() {entries.push((title,page));}}} }
        let mut offsets=Vec::new();let start=pages.last().map_or(0,|p|p+1);
        for (title,page) in entries.iter().take(5){if let Some(i)=(start..pdf.len()).find(|&i|pdf.plumber(i).contains(title.as_str())){offsets.push((i+1) as i64-page);}}
        let offset=offsets.iter().copied().max_by_key(|x|offsets.iter().filter(|v|*v==x).count()).unwrap_or(0);
        let data:Vec<_>=entries.into_iter().map(|(title,page)|serde_json::json!({"title":title,"page":page,"jump_page":page+offset})).collect();
        Ok(serde_json::json!({"success":true,"data":data,"detected_offset":offset}))
    }).await;
    match result{Ok(Ok(data))=>Json(data).into_response(),_=>error(StatusCode::INTERNAL_SERVER_ERROR,"目錄分析失敗")}
}
fn notes_path(id:&str)->std::path::PathBuf{folder().parent().unwrap().join("annotation").join(format!("{id}.json"))}
#[derive(serde::Deserialize)]
struct InsertPage { page:usize, notes:serde_json::Value }
static PAGE_EDIT_LOCK:tokio::sync::Mutex<()> = tokio::sync::Mutex::const_new(());
async fn insert_page(State(state):State<AppState>,headers:HeaderMap,Path(id):Path<String>,Json(input):Json<InsertPage>)->Response {
    let Some(uid)=user(&state,&headers) else{return error(StatusCode::UNAUTHORIZED,"請先登入")};
    if Uuid::parse_str(&id).is_err(){return error(StatusCode::NOT_FOUND,"找不到文件")}
    let _guard=PAGE_EDIT_LOCK.lock().await;
    match owned(&id,uid).await{Ok(true)=>{},Ok(false)=>return error(StatusCode::NOT_FOUND,"找不到文件"),Err(_)=>return error(StatusCode::SERVICE_UNAVAILABLE,"資料庫無法使用")}
    let shifted=match notebook_rust::editor_pages::shift_notes(&input.notes,input.page,true){Ok(x)=>x,Err(e)=>return error(StatusCode::BAD_REQUEST,e)};
    let pdf=folder().join(format!("{id}.pdf")); let notes=notes_path(&id);
    if tokio::fs::create_dir_all(notes.parent().unwrap()).await.is_err(){return error(StatusCode::INTERNAL_SERVER_ERROR,"無法建立筆記資料夾")}
    let suffix=Uuid::new_v4().simple().to_string();
    let new_pdf=pdf.with_extension(format!("{suffix}.new.pdf")); let backup_pdf=pdf.with_extension(format!("{suffix}.bak.pdf"));
    let new_notes=notes.with_extension(format!("{suffix}.new.json")); let backup_notes=notes.with_extension(format!("{suffix}.bak.json"));
    let src=pdf.clone();let dst=new_pdf.clone();let page=input.page;
    let count=match tokio::task::spawn_blocking(move||notebook_rust::editor_pages::write_edited_pdf(&src,&dst,page,true)).await {Ok(Ok(n)) if n<=i32::MAX as usize=>n as i32,Ok(Err(e))=>return error(StatusCode::BAD_REQUEST,&e),_=>return error(StatusCode::INTERNAL_SERVER_ERROR,"PDF 處理失敗")};
    let data=match serde_json::to_vec(&shifted){Ok(v)=>v,Err(_)=>return error(StatusCode::BAD_REQUEST,"筆記格式不正確")};
    if tokio::fs::write(&new_notes,data).await.is_err(){let _=tokio::fs::remove_file(&new_pdf).await;return error(StatusCode::INTERNAL_SERVER_ERROR,"無法保存筆記")}
    let mut db=match database::connect_test_database().await{Ok(db)=>db,Err(_)=>return error(StatusCode::SERVICE_UNAVAILABLE,"資料庫無法使用")};
    if db.simple_query("BEGIN TRANSACTION").await.is_err(){return error(StatusCode::SERVICE_UNAVAILABLE,"無法開始更新")}
    let updated=db.execute("UPDATE dbo.Documents SET Pages=@P1 WHERE DocID=@P2 AND User_ID=@P3",&[&count,&id,&uid]).await;
    if !updated.is_ok_and(|r|r.total()==1){let _=db.simple_query("ROLLBACK TRANSACTION").await;return error(StatusCode::SERVICE_UNAVAILABLE,"無法更新文件頁數")}
    let had_notes=tokio::fs::try_exists(&notes).await.unwrap_or(false);
    let swapped=async{
        tokio::fs::rename(&pdf,&backup_pdf).await?;
        if had_notes {if let Err(e)=tokio::fs::rename(&notes,&backup_notes).await {let _=tokio::fs::rename(&backup_pdf,&pdf).await;return Err(e);}}
        if let Err(e)=tokio::fs::rename(&new_pdf,&pdf).await {let _=tokio::fs::rename(&backup_pdf,&pdf).await;if had_notes {let _=tokio::fs::rename(&backup_notes,&notes).await;}return Err(e);}
        if let Err(e)=tokio::fs::rename(&new_notes,&notes).await {let _=tokio::fs::remove_file(&pdf).await;let _=tokio::fs::rename(&backup_pdf,&pdf).await;if had_notes {let _=tokio::fs::rename(&backup_notes,&notes).await;}return Err(e);}
        Ok::<_,std::io::Error>(())
    }.await;
    if swapped.is_err(){let _=db.simple_query("ROLLBACK TRANSACTION").await;return error(StatusCode::INTERNAL_SERVER_ERROR,"更新檔案失敗，請檢查備份")}
    if db.simple_query("COMMIT TRANSACTION").await.is_err(){return error(StatusCode::INTERNAL_SERVER_ERROR,"資料庫更新狀態不明，請保留備份並聯絡管理員")}
    let _=tokio::fs::remove_file(backup_pdf).await;if had_notes {let _=tokio::fs::remove_file(backup_notes).await;}
    Json(serde_json::json!({"success":true,"new_total_pages":count,"mods":shifted})).into_response()
}
async fn get_notes(State(state):State<AppState>,headers:HeaderMap,Path(id):Path<String>)->Response{
    let Some(uid)=user(&state,&headers) else{return error(StatusCode::UNAUTHORIZED,"請先登入")};if Uuid::parse_str(&id).is_err(){return error(StatusCode::NOT_FOUND,"找不到文件")}
    match owned(&id,uid).await{Ok(true)=>{},Ok(false)=>return error(StatusCode::NOT_FOUND,"找不到文件"),Err(_)=>return error(StatusCode::SERVICE_UNAVAILABLE,"讀取文件失敗")}
    match tokio::fs::read(notes_path(&id)).await{Ok(bytes)=>match serde_json::from_slice::<serde_json::Value>(&bytes){Ok(v)=>Json(v).into_response(),Err(_)=>error(StatusCode::INTERNAL_SERVER_ERROR,"筆記資料無法讀取")},Err(e) if e.kind()==std::io::ErrorKind::NotFound=>Json(serde_json::json!({})).into_response(),Err(_)=>error(StatusCode::INTERNAL_SERVER_ERROR,"讀取筆記失敗")}
}
async fn save_notes(State(state):State<AppState>,headers:HeaderMap,Path(id):Path<String>,Json(notes):Json<serde_json::Value>)->Response{
    let Some(uid)=user(&state,&headers) else{return error(StatusCode::UNAUTHORIZED,"請先登入")};if Uuid::parse_str(&id).is_err()||!notes.is_object(){return error(StatusCode::BAD_REQUEST,"筆記格式不正確")}
    match owned(&id,uid).await{Ok(true)=>{},Ok(false)=>return error(StatusCode::NOT_FOUND,"找不到文件"),Err(_)=>return error(StatusCode::SERVICE_UNAVAILABLE,"讀取文件失敗")}
    let path=notes_path(&id);if tokio::fs::create_dir_all(path.parent().unwrap()).await.is_err(){return error(StatusCode::INTERNAL_SERVER_ERROR,"無法儲存筆記")}
    let temp=path.with_extension(format!("{}.tmp",Uuid::new_v4().simple()));let bytes=match serde_json::to_vec(&notes){Ok(x)=>x,Err(_)=>return error(StatusCode::BAD_REQUEST,"筆記格式不正確")};
    if tokio::fs::write(&temp,bytes).await.is_err(){return error(StatusCode::INTERNAL_SERVER_ERROR,"無法儲存筆記")}
    if tokio::fs::rename(&temp,&path).await.is_err(){let _=tokio::fs::remove_file(temp).await;return error(StatusCode::INTERNAL_SERVER_ERROR,"無法儲存筆記")}
    Json(serde_json::json!({"success":true})).into_response()
}
async fn upload(State(state):State<AppState>,headers:HeaderMap,mut form:Multipart)->Response{
    let Some(uid)=user(&state,&headers) else{return error(StatusCode::UNAUTHORIZED,"請先登入")};
    let mut file=None;let mut filename=String::new();
    loop{let field=match form.next_field().await{Ok(Some(x))=>x,Ok(None)=>break,Err(_)=>return error(StatusCode::BAD_REQUEST,"讀取上傳資料失敗")};if field.name()!=Some("pdf"){continue}if file.is_some(){return error(StatusCode::BAD_REQUEST,"只能上傳一個 PDF")};filename=field.file_name().unwrap_or("").rsplit(['/', '\\']).next().unwrap_or("").to_owned();file=field.bytes().await.ok().map(|x|x.to_vec());}
    let Some(bytes)=file else{return error(StatusCode::BAD_REQUEST,"請選擇 PDF")};
    if filename.is_empty()||filename.chars().count()>512||bytes.len()>256*1024*1024||!bytes.starts_with(b"%PDF-"){return error(StatusCode::BAD_REQUEST,"PDF 或檔名格式不正確")}
    let pdf=bytes.clone();let parsed=tokio::task::spawn_blocking(move||lopdf::Document::load_mem(&pdf).map(|doc|doc.get_pages().len())).await;
    let pages=match parsed{Ok(Ok(n)) if n>0&&n<=i32::MAX as usize=>n as i32,_=>return error(StatusCode::BAD_REQUEST,"PDF 無法讀取")};
    let id=Uuid::new_v4().to_string();let storage=format!("{id}.pdf");let path=folder().join(&storage);
    if tokio::fs::create_dir_all(folder()).await.is_err()||tokio::fs::write(&path,&bytes).await.is_err(){return error(StatusCode::INTERNAL_SERVER_ERROR,"無法儲存文件")}
    let result=async{let mut db=database::connect_test_database().await?;db.execute("INSERT INTO dbo.Documents (DocID,User_ID,OriginalName,StorageName,Pages) VALUES (@P1,@P2,@P3,@P4,@P5)",&[&id,&uid,&filename,&storage,&pages]).await.map_err(|e|e.to_string())?;Ok::<_,String>(())}.await;
    match result{Ok(())=>Json(serde_json::json!({"success":true,"id":id,"name":filename,"pages":pages})).into_response(),Err(e)=>{eprintln!("document upload: {e}");let _=tokio::fs::remove_file(path).await;error(StatusCode::SERVICE_UNAVAILABLE,"儲存文件資料失敗")}}
}
async fn download(State(state):State<AppState>,headers:HeaderMap,Path(id):Path<String>)->Response{
    let Some(uid)=user(&state,&headers) else{return error(StatusCode::UNAUTHORIZED,"請先登入")};if Uuid::parse_str(&id).is_err(){return error(StatusCode::NOT_FOUND,"找不到文件")}
    let result=async{let mut db=database::connect_test_database().await?;let rows=db.query("SELECT StorageName FROM dbo.Documents WHERE DocID=@P1 AND User_ID=@P2",&[&id,&uid]).await.map_err(|e|e.to_string())?.into_first_result().await.map_err(|e|e.to_string())?;Ok::<_,String>(rows.first().and_then(|r|r.get::<&str,_>(0)).map(str::to_owned))}.await;
    let storage=match result{Ok(Some(s))=>s,Ok(None)=>return error(StatusCode::NOT_FOUND,"找不到文件"),Err(_)=>return error(StatusCode::SERVICE_UNAVAILABLE,"讀取文件失敗")};
    if storage!=format!("{id}.pdf"){return error(StatusCode::NOT_FOUND,"找不到文件")}
    match tokio::fs::read(folder().join(storage)).await{Ok(bytes)=>([(header::CONTENT_TYPE,"application/pdf")],bytes).into_response(),Err(_)=>error(StatusCode::NOT_FOUND,"找不到文件")}
}
async fn delete(State(state):State<AppState>,headers:HeaderMap,Path(id):Path<String>)->Response{
    let Some(uid)=user(&state,&headers) else{return error(StatusCode::UNAUTHORIZED,"請先登入")};if Uuid::parse_str(&id).is_err(){return error(StatusCode::NOT_FOUND,"找不到文件")}
    let result=async{let mut db=database::connect_test_database().await?;db.execute("DELETE FROM dbo.Documents WHERE DocID=@P1 AND User_ID=@P2",&[&id,&uid]).await.map(|x|x.total()).map_err(|e|e.to_string())}.await;
    match result{Ok(0)=>error(StatusCode::NOT_FOUND,"找不到文件"),Ok(_)=>{let _=tokio::fs::remove_file(folder().join(format!("{id}.pdf"))).await;let _=tokio::fs::remove_file(folder().parent().unwrap().join("annotation").join(format!("{id}.json"))).await;Json(serde_json::json!({"success":true})).into_response()},Err(_)=>error(StatusCode::SERVICE_UNAVAILABLE,"刪除失敗")}
}
