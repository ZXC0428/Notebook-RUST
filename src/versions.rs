use axum::{extract::{DefaultBodyLimit,Multipart,State,Path,Query},http::{HeaderMap,StatusCode,header},response::{IntoResponse,Response},routing::get,Json,Router};
use serde::{Deserialize,Serialize};
use uuid::Uuid;
use crate::{AppState,auth,database};

#[derive(Serialize)]
struct Version { id:String, file_name:String, version:String, author:String, uploader:String, upload_time:String, pages:i32, size:i64 }
fn user(state:&AppState,headers:&HeaderMap)->Option<Uuid>{
    let secret=state.session_key.as_deref()?;let cookie=headers.get(header::COOKIE)?.to_str().ok()?;
    let now=std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).ok()?.as_secs();
    auth::session_user_id(cookie,secret,now)
}
fn err(status:StatusCode,message:impl ToString)->Response{(status,Json(serde_json::json!({"success":false,"message":message.to_string()}))).into_response()}
fn folder()->std::path::PathBuf{std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("tasks").join("docVersion")}
pub fn routes()->Router<AppState>{Router::new().route("/api/versions",get(list).post(upload).layer(DefaultBodyLimit::max(257*1024*1024))).route("/api/versions/{id}",get(download).patch(edit).delete(delete))}
async fn list(State(state):State<AppState>,headers:HeaderMap)->Response{
    if user(&state,&headers).is_none(){return err(StatusCode::UNAUTHORIZED,"請先登入")}
    let result=async{
        let mut db=database::connect_test_database().await?;
        let rows=db.simple_query("SELECT d.ID,d.FileName,COALESCE(d.Version,N'') AS Version,COALESCE(d.Author,N'') AS Author,COALESCE(u.Name,N'') AS UploaderName,CONVERT(nvarchar(16),d.UploadTime,120) AS Uploaded,d.Pages,d.Size FROM dbo.DocVersion d LEFT JOIN dbo.Users u ON d.Uploader=u.ID ORDER BY d.UploadTime DESC").await.map_err(|e|e.to_string())?.into_first_result().await.map_err(|e|e.to_string())?;
        Ok::<_,String>(rows.into_iter().map(|r|Version{id:r.get::<&str,_>("ID").unwrap_or("").to_owned(),file_name:r.get::<&str,_>("FileName").unwrap_or("").to_owned(),version:r.get::<&str,_>("Version").unwrap_or("").to_owned(),author:r.get::<&str,_>("Author").unwrap_or("").to_owned(),uploader:r.get::<&str,_>("UploaderName").unwrap_or("").to_owned(),upload_time:r.get::<&str,_>("Uploaded").unwrap_or("").to_owned(),pages:r.get::<i32,_>("Pages").unwrap_or(0),size:r.get::<i64,_>("Size").unwrap_or(0)}).collect::<Vec<_>>())
    }.await;
    match result{Ok(rows)=>Json(rows).into_response(),Err(e)=>{eprintln!("version list failed: {e}");err(StatusCode::SERVICE_UNAVAILABLE,"讀取文件版本失敗")}}
}
async fn upload(State(state):State<AppState>,headers:HeaderMap,mut data:Multipart)->Response{
    let Some(uid)=user(&state,&headers) else{return err(StatusCode::UNAUTHORIZED,"請先登入")};
    let allowed=async {let mut db=database::connect_test_database().await?;let rows=db.query("SELECT Position FROM dbo.Users WHERE ID=@P1",&[&uid]).await.map_err(|e|e.to_string())?.into_first_result().await.map_err(|e|e.to_string())?;Ok::<_,String>(rows.first().and_then(|r|r.get::<&str,_>(0)).is_some_and(|r|r=="Admin"||r=="CTR"))}.await;
    match allowed {Ok(true)=>{},Ok(false)=>return err(StatusCode::FORBIDDEN,"權限不足"),Err(_)=>return err(StatusCode::SERVICE_UNAVAILABLE,"資料庫無法使用")}
    let mut pdf=None;let mut filename=String::new();let mut version=String::new();let mut author=String::new();
    loop{let field=match data.next_field().await{Ok(Some(v))=>v,Ok(None)=>break,Err(_)=>return err(StatusCode::BAD_REQUEST,"上傳資料無法讀取")};let name=field.name().unwrap_or("").to_owned();
        match name.as_str(){"file"=>{filename=field.file_name().unwrap_or("").rsplit(['/', '\\']).next().unwrap_or("").to_owned();pdf=field.bytes().await.ok().map(|v|v.to_vec());},"version"=>version=field.text().await.unwrap_or_default(),"author"=>author=field.text().await.unwrap_or_default(),_=>{}}
    }
    let Some(pdf)=pdf else{return err(StatusCode::BAD_REQUEST,"請選擇 PDF")};
    if !pdf.starts_with(b"%PDF-")||pdf.len()>256*1024*1024||filename.is_empty()||filename.chars().count()>512||version.chars().count()>100||author.chars().count()>100{return err(StatusCode::BAD_REQUEST,"檔案或欄位格式不正確")}
    let id=format!("doc{}",Uuid::new_v4().simple());let path=folder().join(format!("{id}.pdf"));
    if let Err(e)=tokio::fs::create_dir_all(folder()).await{eprintln!("version directory: {e}");return err(StatusCode::INTERNAL_SERVER_ERROR,"無法儲存文件")}
    if tokio::fs::write(&path,&pdf).await.is_err(){return err(StatusCode::INTERNAL_SERVER_ERROR,"無法儲存文件")}
    let parse_path=path.clone();let parsed=tokio::task::spawn_blocking(move||notebook_rust::mapping::extract_pages(&parse_path).map(|x|x.len() as i32).map_err(|e|e.to_string())).await;
    let pages=match parsed{Ok(Ok(n)) if n>0=>n,_=>{let _=tokio::fs::remove_file(&path).await;return err(StatusCode::BAD_REQUEST,"PDF 無法讀取")}};
    let result=async{let mut db=database::connect_test_database().await?;let size=pdf.len() as i64;db.execute("INSERT INTO dbo.DocVersion (ID,FileName,Author,Uploader,Size,Pages,Version) VALUES (@P1,@P2,@P3,@P4,@P5,@P6,@P7)",&[&id,&filename,&author,&uid,&size,&pages,&version]).await.map_err(|e|e.to_string())?;Ok::<_,String>(())}.await;
    match result{Ok(())=>(axum::Extension(crate::audit::Files(filename)),Json(serde_json::json!({"success":true,"id":id}))).into_response(),Err(e)=>{eprintln!("version insert failed: {e}");let _=tokio::fs::remove_file(path).await;err(StatusCode::SERVICE_UNAVAILABLE,"儲存文件版本失敗")}}
}
fn valid_id(id:&str)->bool{id.starts_with("doc")&&(id.len()==11||id.len()==35)&&id[3..].bytes().all(|b|b.is_ascii_hexdigit())}
#[derive(Deserialize)]
struct VersionEdit { file_name:String, version:String, author:String }
async fn edit(State(state):State<AppState>,headers:HeaderMap,Path(id):Path<String>,Json(mut input):Json<VersionEdit>)->Response{
    let Some(uid)=user(&state,&headers) else{return err(StatusCode::UNAUTHORIZED,"請先登入")};
    if !valid_id(&id){return err(StatusCode::NOT_FOUND,"找不到文件")}
    input.file_name=input.file_name.trim().to_owned();
    if !input.file_name.to_ascii_lowercase().ends_with(".pdf"){input.file_name.push_str(".pdf")}
    if input.file_name==".pdf"||input.file_name.chars().count()>512||input.version.chars().count()>100||input.author.chars().count()>100||input.file_name.chars().any(|c|c=='/'||c=='\\') {return err(StatusCode::BAD_REQUEST,"欄位格式不正確")}
    let result=async{let mut db=database::connect_test_database().await?;let rows=db.query("SELECT Position FROM dbo.Users WHERE ID=@P1",&[&uid]).await.map_err(|e|e.to_string())?.into_first_result().await.map_err(|e|e.to_string())?;let role=rows.first().and_then(|r|r.get::<&str,_>(0)).unwrap_or("");if role!="Admin"&&role!="CTR"{return Err("permission".to_owned())}let result=db.execute("UPDATE dbo.DocVersion SET FileName=@P1,Version=@P2,Author=@P3 WHERE ID=@P4",&[&input.file_name,&input.version,&input.author,&id]).await.map_err(|e|e.to_string())?;Ok::<_,String>(result.total())}.await;
    match result{Ok(0)=>err(StatusCode::NOT_FOUND,"找不到文件"),Ok(_)=>Json(serde_json::json!({"success":true})).into_response(),Err(e) if e=="permission"=>err(StatusCode::FORBIDDEN,"權限不足"),Err(e)=>{eprintln!("version edit failed: {e}");err(StatusCode::SERVICE_UNAVAILABLE,"更新失敗")}}
}
async fn download(State(state):State<AppState>,headers:HeaderMap,Path(id):Path<String>,Query(query):Query<std::collections::HashMap<String,String>>)->Response{
    if user(&state,&headers).is_none(){return err(StatusCode::UNAUTHORIZED,"請先登入")}
    if !valid_id(&id){return err(StatusCode::NOT_FOUND,"找不到文件")}
    let found=async{let mut db=database::connect_test_database().await?;let rows=db.query("SELECT FileName FROM dbo.DocVersion WHERE ID=@P1",&[&id]).await.map_err(|e|e.to_string())?.into_first_result().await.map_err(|e|e.to_string())?;Ok::<_,String>(rows.first().map(|r|r.get::<&str,_>(0).unwrap_or("document.pdf").to_owned()))}.await;
    let name=match found{Ok(Some(name))=>name,Ok(None)=>return err(StatusCode::NOT_FOUND,"找不到文件"),Err(_)=>return err(StatusCode::SERVICE_UNAVAILABLE,"資料庫無法使用")};
    let kind=if query.get("download").is_some(){"attachment"}else{"inline"};
    match tokio::fs::read(folder().join(format!("{id}.pdf"))).await{Ok(bytes)=>([(header::CONTENT_TYPE,"application/pdf".to_owned()),(header::CONTENT_DISPOSITION,crate::layout::disposition(kind,&name))],bytes).into_response(),Err(_)=>err(StatusCode::NOT_FOUND,"找不到文件")}
}
async fn delete(State(state):State<AppState>,headers:HeaderMap,Path(id):Path<String>)->Response{
    let Some(uid)=user(&state,&headers) else{return err(StatusCode::UNAUTHORIZED,"請先登入")};if !valid_id(&id){return err(StatusCode::NOT_FOUND,"找不到文件")}
    let result=async{let mut db=database::connect_test_database().await?;let rows=db.query("SELECT Position FROM dbo.Users WHERE ID=@P1",&[&uid]).await.map_err(|e|e.to_string())?.into_first_result().await.map_err(|e|e.to_string())?;let role=rows.first().and_then(|r|r.get::<&str,_>(0)).unwrap_or("");if role!="Admin"&&role!="CTR"{return Err("permission".to_owned())}let result=db.execute("DELETE FROM dbo.DocVersion WHERE ID=@P1 AND NOT EXISTS(SELECT 1 FROM dbo.MappingRecord WHERE OldDocID=@P1 OR NewDocID=@P1)",&[&id]).await.map_err(|e|e.to_string())?;Ok::<_,String>(result.total())}.await;
    match result{Ok(0)=>err(StatusCode::CONFLICT,"文件不存在或已有比對紀錄"),Ok(_)=>{let _=tokio::fs::remove_file(folder().join(format!("{id}.pdf"))).await;Json(serde_json::json!({"success":true})).into_response()},Err(e) if e=="permission"=>err(StatusCode::FORBIDDEN,"權限不足"),Err(e)=>{eprintln!("version delete failed: {e}");err(StatusCode::SERVICE_UNAVAILABLE,"刪除失敗")}}
}

