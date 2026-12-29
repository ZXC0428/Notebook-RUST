use axum::{extract::State, http::{header, HeaderMap, StatusCode}, response::{IntoResponse, Response}, Json};
use crate::{auth, database, task_queue, AppState};

pub async fn profile_summary(State(state):State<AppState>,headers:HeaderMap)->Response {
    let uid=state.session_key.as_deref().and_then(|secret|{let cookie=headers.get(header::COOKIE)?.to_str().ok()?;let now=std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).ok()?.as_secs();auth::session_user_id(cookie,secret,now)});
    let Some(uid)=uid else{return StatusCode::UNAUTHORIZED.into_response()};
    let result=async{let mut db=database::connect_test_database().await?;let rows=db.query("SELECT UserID,Name,Position FROM dbo.Users WHERE ID=@P1",&[&uid]).await.map_err(|e|e.to_string())?.into_first_result().await.map_err(|e|e.to_string())?;Ok::<_,String>(rows.first().map(|r|serde_json::json!({"user_id":r.get::<&str,_>("UserID").unwrap_or(""),"name":r.get::<&str,_>("Name").unwrap_or(""),"position":r.get::<&str,_>("Position").unwrap_or("")})))}.await;
    match result{Ok(Some(data))=>Json(data).into_response(),Ok(None)=>StatusCode::UNAUTHORIZED.into_response(),Err(_)=>StatusCode::SERVICE_UNAVAILABLE.into_response()}
}

pub async fn data(State(state): State<AppState>, headers: HeaderMap) -> Response {
    home_data(state, headers, 10).await
}

/// Every transfer record of the signed-in user, as listed on Flask's `/notes` page.
pub async fn transfers(State(state): State<AppState>, headers: HeaderMap) -> Response {
    home_data(state, headers, i32::MAX).await
}

async fn home_data(state: AppState, headers: HeaderMap, limit: i32) -> Response {
    let id = state.session_key.as_deref().and_then(|secret| {
        let cookie = headers.get(header::COOKIE)?.to_str().ok()?;
        let now = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).ok()?.as_secs();
        auth::session_user_id(cookie, secret, now)
    });
    let Some(id) = id else { return StatusCode::UNAUTHORIZED.into_response() };
    let result = async {
        let mut db = database::connect_test_database().await?;
        let documents = db.query("SELECT DocID, OriginalName, Pages, CONVERT(nvarchar(16), UploadTime, 120) AS Uploaded FROM dbo.Documents WHERE User_ID=@P1 ORDER BY UploadTime DESC", &[&id]).await.map_err(|e|e.to_string())?.into_first_result().await.map_err(|e|e.to_string())?;
        let documents: Vec<_> = documents.into_iter().map(|r| serde_json::json!({"id":r.get::<&str,_>("DocID").unwrap_or(""), "name":r.get::<&str,_>("OriginalName").unwrap_or(""), "pages":r.get::<i32,_>("Pages").unwrap_or(0), "time":r.get::<&str,_>("Uploaded").unwrap_or("")})).collect();
        let _ = db.simple_query("IF COL_LENGTH('dbo.NoteTransferHistory','RustElapsedMs') IS NULL ALTER TABLE dbo.NoteTransferHistory ADD RustElapsedMs bigint NULL").await;
        let history = db.query("SELECT TOP (@P2) H.TransferID, H.SourceFileName, H.ResultName, CONVERT(nvarchar(16), H.CreateTime, 120) AS Created, COALESCE(H.RustElapsedMs,0) AS ElapsedMs, V_Old.Version AS OldV, V_New.Version AS NewV, T.Status AS TaskStatus, CONVERT(nvarchar(40),T.StartedAt,126) AS Started, CONVERT(nvarchar(40),T.FinishedAt,126) AS Finished FROM dbo.NoteTransferHistory H LEFT JOIN dbo.BackgroundTasks T ON T.TaskID=H.TransferID LEFT JOIN dbo.MappingRecord M ON H.MappingID=M.RecordID LEFT JOIN dbo.DocVersion V_Old ON M.OldDocID=V_Old.ID LEFT JOIN dbo.DocVersion V_New ON M.NewDocID=V_New.ID WHERE H.UserID=@P1 ORDER BY H.CreateTime DESC", &[&id, &limit]).await.map_err(|e|e.to_string())?.into_first_result().await.map_err(|e|e.to_string())?;
        let history: Vec<_> = history.into_iter().map(|r| {
            let id = r.get::<&str,_>("TransferID").unwrap_or("").to_owned();
            let result = task_queue::note_result(r.get("TaskStatus"), r.get("ResultName").unwrap_or("")).to_owned();
            let elapsed = r.get::<i64,_>("ElapsedMs").unwrap_or(0);
            // Absent for transfers made before the notes to check were reported.
            let unsure: serde_json::Value = std::fs::read(notebook_rust::paths::root().join("tasks/note").join(&id).join("unsure.json")).ok()
                .and_then(|bytes| serde_json::from_slice(&bytes).ok()).unwrap_or_default();
            let elapsed = if elapsed > 0 { elapsed } else {
                let dir = notebook_rust::paths::root().join("tasks/note").join(&id);
                let source_path = dir.join("source.pdf");
                let source_path = if source_path.is_file() { source_path } else {
                    std::fs::read_dir(&dir).ok().and_then(|entries| entries.filter_map(Result::ok).map(|e| e.path()).find(|p| p.is_file() && p.file_name().and_then(|n| n.to_str()) != Some("mapping.csv") && p.file_name().and_then(|n| n.to_str()).map(|n| n != result && !n.starts_with("Move_")).unwrap_or(false))).unwrap_or(source_path)
                };
                let start = std::fs::metadata(source_path).and_then(|m| m.modified());
                let end = std::fs::metadata(dir.join(&result)).and_then(|m| m.modified());
                match (start, end) { (Ok(a), Ok(b)) => b.duration_since(a).ok().map(|d| d.as_millis() as i64).unwrap_or(0), _ => 0 }
            };
            serde_json::json!({"id":id, "name":r.get::<&str,_>("SourceFileName").unwrap_or(""), "result":result, "unsure":unsure, "time":r.get::<&str,_>("Created").unwrap_or(""), "elapsed_ms":elapsed, "started_at":r.get::<&str,_>("Started"), "finished_at":r.get::<&str,_>("Finished"), "old":r.get::<&str,_>("OldV").unwrap_or(""), "new":r.get::<&str,_>("NewV").unwrap_or("")})
        }).collect();
        Ok::<_,String>(serde_json::json!({"documents":documents,"history":history}))
    }.await;
    match result { Ok(data) => Json(data).into_response(), Err(e) => { eprintln!("home data: {e}"); (StatusCode::SERVICE_UNAVAILABLE, "讀取資料失敗").into_response() } }
}

pub async fn download_transfer(State(state): State<AppState>, headers: HeaderMap, axum::extract::Path(record): axum::extract::Path<String>) -> Response {
    let id = state.session_key.as_deref().and_then(|secret| {
        let cookie = headers.get(header::COOKIE)?.to_str().ok()?;
        let now = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).ok()?.as_secs();
        auth::session_user_id(cookie, secret, now)
    });
    let Some(uid)=id else{return StatusCode::UNAUTHORIZED.into_response()};
    let (source, path) = match transfer_file(&record, uid).await {
        Ok(Some(found)) => found,
        Ok(None) => return StatusCode::NOT_FOUND.into_response(),
        Err(e) => { eprintln!("transfer download: {e}"); return StatusCode::SERVICE_UNAVAILABLE.into_response() }
    };
    match tokio::fs::read(path).await {
        Ok(bytes) => ([(header::CONTENT_TYPE, "application/pdf".to_owned()), (header::CONTENT_DISPOSITION, crate::layout::disposition("attachment", &moved_name(&source)))], bytes).into_response(),
        Err(_) => StatusCode::NOT_FOUND.into_response(),
    }
}

/// The uploaded file's name and the finished PDF of one of the user's transfers.
async fn transfer_file(record: &str, uid: uuid::Uuid) -> Result<Option<(String, std::path::PathBuf)>, String> {
    let Some(suffix) = record.strip_prefix("note") else { return Ok(None) };
    if !matches!(suffix.len(), 8 | 32) || !suffix.bytes().all(|b| b.is_ascii_hexdigit()) { return Ok(None) }
    let mut db = database::connect_test_database().await?;
    let rows = db.query("SELECT ResultName,SourceFileName FROM dbo.NoteTransferHistory WHERE TransferID=@P1 AND UserID=@P2", &[&record, &uid]).await.map_err(|e| e.to_string())?
        .into_first_result().await.map_err(|e| e.to_string())?;
    let Some(row) = rows.first() else { return Ok(None) };
    let result = row.get::<&str, _>("ResultName").unwrap_or("");
    if !result.to_ascii_lowercase().ends_with(".pdf") || result.contains(['/', '\\']) || result == ".pdf" { return Ok(None) }
    let path = notebook_rust::paths::root().join("tasks/note").join(record).join(result);
    Ok(Some((row.get::<&str, _>("SourceFileName").unwrap_or("").to_owned(), path)))
}

fn moved_name(source: &str) -> String {
    let source = source.rsplit(['/', '\\']).next().unwrap_or("");
    format!("{}_Move.pdf", source.rsplit_once('.').map_or(source, |(base, _)| base))
}

fn zip_files(files: Vec<(String, std::path::PathBuf)>) -> Result<Vec<u8>, String> {
    use std::io::Write;
    let mut zip = zip::ZipWriter::new(std::io::Cursor::new(Vec::new()));
    let mut used = std::collections::HashSet::new();
    for (source, path) in files {
        let Ok(bytes) = std::fs::read(&path) else { continue };
        let name = moved_name(&source);
        let base = name.trim_end_matches(".pdf");
        // Notes transferred from the same file would otherwise overwrite each other when unpacked.
        let name = (1..).map(|n| if n == 1 { name.clone() } else { format!("{base} ({n}).pdf") })
            .find(|name| used.insert(name.to_lowercase())).expect("an unused number exists");
        zip.start_file(name, zip::write::SimpleFileOptions::default()).map_err(|e| e.to_string())?;
        zip.write_all(&bytes).map_err(|e| e.to_string())?;
    }
    if used.is_empty() { return Ok(Vec::new()) }
    Ok(zip.finish().map_err(|e| e.to_string())?.into_inner())
}

#[derive(serde::Deserialize)]
pub struct BatchDownload { #[serde(default)] ids: String }

/// `ids` is a comma-separated list, sent by an ordinary form so the browser saves the file itself.
pub async fn batch_download(State(state): State<AppState>, headers: HeaderMap, axum::Form(form): axum::Form<BatchDownload>) -> Response {
    let Some(uid) = crate::layout::session_id(&state, &headers) else { return StatusCode::UNAUTHORIZED.into_response() };
    let mut files = Vec::new();
    for id in form.ids.split(',').filter(|id| !id.is_empty()) {
        match transfer_file(id, uid).await {
            Ok(Some(found)) => files.push(found),
            Ok(None) => {}
            Err(e) => { eprintln!("batch download: {e}"); return (StatusCode::SERVICE_UNAVAILABLE, "資料庫暫時無法使用，請稍後再試。").into_response() }
        }
    }
    match tokio::task::spawn_blocking(move || zip_files(files)).await.map_err(|e| e.to_string()).and_then(|r| r) {
        Ok(bytes) if bytes.is_empty() => (StatusCode::NOT_FOUND, "選取的紀錄沒有可下載的檔案。").into_response(),
        Ok(bytes) => ([(header::CONTENT_TYPE, "application/zip"), (header::CONTENT_DISPOSITION, "attachment; filename=batch_notes_download.zip")], bytes).into_response(),
        Err(e) => { eprintln!("batch download: {e}"); (StatusCode::INTERNAL_SERVER_ERROR, "無法建立壓縮檔，請稍後再試。").into_response() }
    }
}

pub async fn delete_transfer(State(state): State<AppState>, headers: HeaderMap, axum::extract::Path(record): axum::extract::Path<String>) -> Response {
    let uid = state.session_key.as_deref().and_then(|secret| {
        let cookie = headers.get(header::COOKIE)?.to_str().ok()?;
        let now = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).ok()?.as_secs();
        auth::session_user_id(cookie, secret, now)
    });
    let Some(uid) = uid else { return StatusCode::UNAUTHORIZED.into_response() };
    let Some(suffix) = record.strip_prefix("note") else { return StatusCode::NOT_FOUND.into_response() };
    if !matches!(suffix.len(), 8 | 32) || !suffix.bytes().all(|b| b.is_ascii_hexdigit()) { return StatusCode::NOT_FOUND.into_response() }
    let result = async {
        let mut db = database::connect_test_database().await?;
        let changed = db.execute("DELETE FROM dbo.NoteTransferHistory WHERE TransferID=@P1 AND UserID=@P2; IF @@ROWCOUNT>0 DELETE FROM dbo.BackgroundTasks WHERE TaskID=@P1", &[&record, &uid]).await.map_err(|e| e.to_string())?;
        Ok::<_, String>(changed.total())
    }.await;
    match result {
        Ok(0) => StatusCode::NOT_FOUND.into_response(),
        Ok(_) => {
            let path = notebook_rust::paths::root().join("tasks/note").join(&record);
            let _ = tokio::fs::remove_dir_all(path).await;
            Json(serde_json::json!({"success":true})).into_response()
        }
        Err(e) => { eprintln!("transfer delete: {e}"); StatusCode::SERVICE_UNAVAILABLE.into_response() }
    }
}

pub async fn mapping_history(State(state): State<AppState>, headers: HeaderMap) -> Response {
    let id = state.session_key.as_deref().and_then(|secret| {
        let cookie = headers.get(header::COOKIE)?.to_str().ok()?;
        let now = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).ok()?.as_secs();
        auth::session_user_id(cookie, secret, now)
    });
    let Some(uid) = id else { return StatusCode::UNAUTHORIZED.into_response() };
    let result = async {
        let mut db = database::connect_test_database().await?;
        let _ = db.simple_query("IF COL_LENGTH('dbo.MappingRecord','RustElapsedMs') IS NULL ALTER TABLE dbo.MappingRecord ADD RustElapsedMs bigint NULL").await;
        let rows=db.query("SELECT M.RecordID, T.ErrorMessage, (SELECT Position FROM dbo.Users WHERE ID=@P1) AS ViewerRole, M.OldDocID, M.NewDocID, M.Status, M.IsPublish, CONVERT(nvarchar(19),M.CreateTime,120) AS Created, COALESCE(M.RustElapsedMs,0) AS ElapsedMs, O.FileName AS OldName, O.Version AS OldVersion, N.FileName AS NewName, N.Version AS NewVersion, U.Name AS Creator, T.Status AS TaskStatus, CONVERT(nvarchar(40),T.StartedAt,126) AS Started, CONVERT(nvarchar(40),T.FinishedAt,126) AS Finished FROM dbo.MappingRecord M JOIN dbo.Users U ON U.ID=M.Creator LEFT JOIN dbo.BackgroundTasks T ON T.TaskID=M.RecordID LEFT JOIN dbo.DocVersion O ON O.ID=M.OldDocID LEFT JOIN dbo.DocVersion N ON N.ID=M.NewDocID ORDER BY M.CreateTime DESC",&[&uid]).await.map_err(|e|e.to_string())?.into_first_result().await.map_err(|e|e.to_string())?;
        Ok::<_,String>(rows.into_iter().map(|r| {
            let id=r.get::<&str,_>("RecordID").unwrap_or("").to_owned();
            let elapsed=r.get::<i64,_>("ElapsedMs").unwrap_or(0);
            let elapsed=if elapsed>0{elapsed}else{let dir=notebook_rust::paths::root().join("tasks/docMapResult").join(&id);let start=std::fs::metadata(&dir).and_then(|m|m.created());let end=std::fs::metadata(dir.join(format!("{id}_template.pdf"))).and_then(|m|m.modified());match(start,end){(Ok(a),Ok(b))=>b.duration_since(a).ok().map(|d|d.as_millis() as i64).unwrap_or(0),_=>0}};
            let state=task_queue::mapping_state(r.get("TaskStatus"),r.get::<i32,_>("Status")==Some(1));
            // Only the people who run comparisons see why one failed.
            let manager=matches!(r.get::<&str,_>("ViewerRole"),Some("Admin"|"CTR"));
            let (error,error_detail)=if manager&&state=="ERROR"{crate::failure::explain(r.get::<&str,_>("ErrorMessage").unwrap_or(""))}else{Default::default()};
            serde_json::json!({"error":error,"error_detail":error_detail,"id":id,"old_id":r.get::<&str,_>("OldDocID").unwrap_or(""),"new_id":r.get::<&str,_>("NewDocID").unwrap_or(""),"status":r.get::<i32,_>("Status").unwrap_or(0),"state":state,"started_at":r.get::<&str,_>("Started"),"finished_at":r.get::<&str,_>("Finished"),"published":r.get::<bool,_>("IsPublish").unwrap_or(false),"time":r.get::<&str,_>("Created").unwrap_or(""),"elapsed_ms":elapsed,"old_name":r.get::<&str,_>("OldName").unwrap_or(""),"old_version":r.get::<&str,_>("OldVersion").unwrap_or(""),"new_name":r.get::<&str,_>("NewName").unwrap_or(""),"new_version":r.get::<&str,_>("NewVersion").unwrap_or(""),"creator":r.get::<&str,_>("Creator").unwrap_or("")})
        }).collect::<Vec<_>>())
    }.await;
    match result { Ok(data)=>Json(data).into_response(),Err(e)=>{eprintln!("mapping history: {e}");StatusCode::SERVICE_UNAVAILABLE.into_response()} }
}

#[derive(serde::Deserialize)]
pub struct PublishMapping { published: bool }
pub async fn publish_mapping(State(state):State<AppState>,headers:HeaderMap,axum::extract::Path(record):axum::extract::Path<String>,Json(input):Json<PublishMapping>)->Response {
    let id=state.session_key.as_deref().and_then(|secret|{let cookie=headers.get(header::COOKIE)?.to_str().ok()?;let now=std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).ok()?.as_secs();auth::session_user_id(cookie,secret,now)});
    let Some(uid)=id else{return StatusCode::UNAUTHORIZED.into_response()};
    let Some(suffix)=record.strip_prefix("map") else{return StatusCode::NOT_FOUND.into_response()};
    if !matches!(suffix.len(),8|32)||!suffix.bytes().all(|b|b.is_ascii_hexdigit()){return StatusCode::NOT_FOUND.into_response()}
    let result=async{let mut db=database::connect_test_database().await?;let rows=db.query("SELECT Position FROM dbo.Users WHERE ID=@P1",&[&uid]).await.map_err(|e|e.to_string())?.into_first_result().await.map_err(|e|e.to_string())?;let allowed=rows.first().and_then(|r|r.get::<&str,_>(0)).is_some_and(|role|role=="Admin"||role=="CTR");if !allowed{return Ok::<_,String>(None)}let updated=db.execute("UPDATE dbo.MappingRecord SET IsPublish=@P1 WHERE RecordID=@P2 AND Status=1",&[&input.published,&record]).await.map_err(|e|e.to_string())?;Ok(Some(updated.total()))}.await;
    match result{Ok(None)=>StatusCode::FORBIDDEN.into_response(),Ok(Some(0))=>StatusCode::NOT_FOUND.into_response(),Ok(Some(_))=>Json(serde_json::json!({"success":true})).into_response(),Err(e)=>{eprintln!("mapping publish: {e}");StatusCode::SERVICE_UNAVAILABLE.into_response()}}
}

pub async fn delete_mapping(State(state):State<AppState>,headers:HeaderMap,axum::extract::Path(record):axum::extract::Path<String>)->Response {
    let uid=state.session_key.as_deref().and_then(|secret|{let cookie=headers.get(header::COOKIE)?.to_str().ok()?;let now=std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).ok()?.as_secs();auth::session_user_id(cookie,secret,now)});
    let Some(uid)=uid else{return StatusCode::UNAUTHORIZED.into_response()};let Some(suffix)=record.strip_prefix("map") else{return StatusCode::NOT_FOUND.into_response()};
    if !matches!(suffix.len(),8|32)||!suffix.bytes().all(|b|b.is_ascii_hexdigit()){return StatusCode::NOT_FOUND.into_response()}
    let result=async{
        let mut db=database::connect_test_database().await?;
        let roles=db.query("SELECT Position FROM dbo.Users WHERE ID=@P1",&[&uid]).await.map_err(|e|e.to_string())?.into_first_result().await.map_err(|e|e.to_string())?;
        if !roles.first().and_then(|r|r.get::<&str,_>(0)).is_some_and(|role|role=="Admin"||role=="CTR"){return Ok::<_,String>(None)}
        let sql="SET XACT_ABORT ON; BEGIN TRY BEGIN TRANSACTION; DECLARE @ids TABLE (id nvarchar(100)); IF NOT EXISTS (SELECT 1 FROM dbo.MappingRecord WITH (UPDLOCK, HOLDLOCK) WHERE RecordID=@P1) BEGIN ROLLBACK TRANSACTION; SELECT CAST(NULL AS nvarchar(100)) AS id WHERE 1=0; RETURN; END; DELETE FROM dbo.NoteTransferHistory OUTPUT DELETED.TransferID INTO @ids WHERE MappingID=@P1; DELETE FROM dbo.MappingRecord WHERE RecordID=@P1; DELETE FROM dbo.BackgroundTasks WHERE TaskID=@P1 OR TaskID IN (SELECT id FROM @ids); COMMIT TRANSACTION; SELECT id FROM @ids UNION ALL SELECT CAST('' AS nvarchar(100)); END TRY BEGIN CATCH IF @@TRANCOUNT > 0 ROLLBACK TRANSACTION; THROW; END CATCH";
        let rows=db.query(sql,&[&record]).await.map_err(|e|e.to_string())?.into_first_result().await.map_err(|e|e.to_string())?;
        if rows.is_empty(){return Ok(Some(None))}
        let ids=rows.iter().filter_map(|r|r.get::<&str,_>("id")).filter(|id|!id.is_empty()).map(str::to_owned).collect::<Vec<_>>();
        Ok(Some(Some(ids)))
    }.await;
    match result{Ok(None)=>StatusCode::FORBIDDEN.into_response(),Ok(Some(None))=>StatusCode::NOT_FOUND.into_response(),Ok(Some(Some(ids)))=>{
        let root=notebook_rust::paths::root().join("tasks");
        for id in ids { if let Some(s)=id.strip_prefix("note") { if matches!(s.len(),8|32)&&s.bytes().all(|b|b.is_ascii_hexdigit()){if let Err(e)=tokio::fs::remove_dir_all(root.join("note").join(&id)).await {if e.kind()!=std::io::ErrorKind::NotFound {eprintln!("transfer cleanup {id}: {e}");}}} } }
        if let Err(e)=tokio::fs::remove_dir_all(root.join("docMapResult").join(&record)).await {if e.kind()!=std::io::ErrorKind::NotFound {eprintln!("mapping cleanup {record}: {e}");}}
        Json(serde_json::json!({"success":true})).into_response()
    },Err(e)=>{eprintln!("mapping delete: {e}");StatusCode::SERVICE_UNAVAILABLE.into_response()}}
}

pub async fn download_mapping(State(state):State<AppState>,headers:HeaderMap,axum::extract::Path(record):axum::extract::Path<String>)->Response {
    let uid=state.session_key.as_deref().and_then(|secret|{let cookie=headers.get(header::COOKIE)?.to_str().ok()?;let now=std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).ok()?.as_secs();auth::session_user_id(cookie,secret,now)});
    if uid.is_none(){return StatusCode::UNAUTHORIZED.into_response()}let Some(suffix)=record.strip_prefix("map") else{return StatusCode::NOT_FOUND.into_response()};
    if !matches!(suffix.len(),8|32)||!suffix.bytes().all(|b|b.is_ascii_hexdigit()){return StatusCode::NOT_FOUND.into_response()}
    let exists=async{let mut db=database::connect_test_database().await?;let rows=db.query("SELECT RecordID FROM dbo.MappingRecord WHERE RecordID=@P1",&[&record]).await.map_err(|e|e.to_string())?.into_first_result().await.map_err(|e|e.to_string())?;Ok::<_,String>(!rows.is_empty())}.await;
    match exists{Ok(true)=>{},Ok(false)=>return StatusCode::NOT_FOUND.into_response(),Err(_)=>return StatusCode::SERVICE_UNAVAILABLE.into_response()}
    let path=notebook_rust::paths::root().join("tasks/docMapResult").join(&record).join(format!("{record}.csv"));
    match tokio::fs::read(path).await{Ok(bytes)=>([(header::CONTENT_TYPE,"text/csv; charset=utf-8".to_owned()),(header::CONTENT_DISPOSITION,format!("attachment; filename={record}.csv"))],bytes).into_response(),Err(_)=>StatusCode::NOT_FOUND.into_response()}
}
