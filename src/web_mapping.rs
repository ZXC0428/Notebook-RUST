use axum::{
    extract::{DefaultBodyLimit, Multipart},
    http::{header, HeaderValue, StatusCode},
    response::{Html, IntoResponse, Response},
    routing::{get, post},
    Json, Router,
};
use serde::Serialize;
use std::{path::PathBuf, time::Instant};
use tokio::fs;
use uuid::Uuid;

const MAX_FILE_BYTES: usize = 256 * 1024 * 1024;

#[derive(Serialize)]
pub(crate) struct MappingRow {
    pub(crate) old_page: usize,
    pub(crate) new_page: Option<usize>,
    pub(crate) similarity: Option<f64>,
    pub(crate) mode: String,
    pub(crate) confidence: &'static str,
    pub(crate) note: &'static str,
}

#[derive(Serialize)]
pub(crate) struct MappingReport {
    engine: &'static str,
    elapsed_ms: u128,
    old_total_pages: usize,
    new_total_pages: usize,
    matched_pages: usize,
    unmatched_pages: Vec<usize>,
    pub(crate) rows: Vec<MappingRow>,
    #[serde(skip)]
    pub(crate) inserted_pages: Vec<usize>,
}

#[derive(Serialize)]
struct ErrorBody { status: &'static str, message: String }

pub fn routes<S>() -> Router<S> where S: Clone + Send + Sync + 'static {
    Router::new()
        .route("/transfer", get(transfer_page))
        .route("/api/transfer/run", post(transfer).layer(DefaultBodyLimit::max(MAX_FILE_BYTES * 3 + 1024 * 1024)))
        .route("/api/mapping/compare", post(compare).layer(DefaultBodyLimit::max(MAX_FILE_BYTES * 2 + 1024 * 1024)))
}

async fn transfer_page() -> Html<&'static str> {
    Html(include_str!("../templates/notes_rust.html"))
}

async fn transfer(mut multipart: Multipart) -> Response {
    let mut old: Option<Vec<u8>> = None;
    let mut new: Option<Vec<u8>> = None;
    let mut annotated: Option<Vec<u8>> = None;
    loop {
        let field = match multipart.next_field().await {
            Ok(Some(field)) => field,
            Ok(None) => break,
            Err(error) => return error_response(StatusCode::BAD_REQUEST, format!("讀取上傳資料失敗：{error}")),
        };
        let name = field.name().unwrap_or_default().to_owned();
        if !matches!(name.as_str(), "old_pdf" | "new_pdf" | "annotated_pdf") { continue; }
        let bytes = match field.bytes().await {
            Ok(bytes) if !bytes.is_empty() && bytes.len() <= MAX_FILE_BYTES => bytes.to_vec(),
            Ok(bytes) if bytes.len() > MAX_FILE_BYTES => return error_response(StatusCode::PAYLOAD_TOO_LARGE, "單一 PDF 不可超過 256 MB".into()),
            Ok(_) => return error_response(StatusCode::BAD_REQUEST, "PDF 檔案是空的".into()),
            Err(error) => return error_response(StatusCode::BAD_REQUEST, format!("讀取 PDF 失敗：{error}")),
        };
        if !bytes.starts_with(b"%PDF-") { return error_response(StatusCode::UNSUPPORTED_MEDIA_TYPE, "檔案不是有效的 PDF".into()); }
        let target = match name.as_str() { "old_pdf"=>&mut old, "new_pdf"=>&mut new, _=>&mut annotated };
        if target.replace(bytes).is_some() { return error_response(StatusCode::BAD_REQUEST, "每個欄位只能上傳一份 PDF".into()); }
    }
    let (Some(old_bytes),Some(new_bytes),Some(annotated_bytes))=(old,new,annotated) else {
        return error_response(StatusCode::BAD_REQUEST, "請選擇舊版手冊、新版手冊和含筆記的舊版 PDF".into());
    };
    let task_dir=std::env::temp_dir().join(format!("notebook-rust-transfer-{}",Uuid::new_v4().simple()));
    if let Err(e)=fs::create_dir_all(&task_dir).await{return error_response(StatusCode::INTERNAL_SERVER_ERROR,e.to_string())}
    let old_path=task_dir.join("old.pdf");let new_path=task_dir.join("new.pdf");let notes_path=task_dir.join("annotated.pdf");
    for (path,data) in [(&old_path,old_bytes),(&new_path,new_bytes),(&notes_path,annotated_bytes)] {
        if let Err(e)=fs::write(path,data).await{let _=fs::remove_dir_all(&task_dir).await;return error_response(StatusCode::INTERNAL_SERVER_ERROR,e.to_string())}
    }
    let result=tokio::task::spawn_blocking({let task_dir=task_dir.clone();move||run_transfer(&task_dir,&old_path,&new_path,&notes_path)}).await;
    let _=fs::remove_dir_all(&task_dir).await;
    match result {
        Ok(Ok((pdf,elapsed,copied,relocated)))=>{
            let mut response=Response::new(axum::body::Body::from(pdf));
            *response.status_mut()=StatusCode::OK;
            response.headers_mut().insert(header::CONTENT_TYPE,HeaderValue::from_static("application/pdf"));
            response.headers_mut().insert(header::CONTENT_DISPOSITION,HeaderValue::from_static("attachment; filename=Notebook-RUST-transferred.pdf"));
            for (key,value) in [("x-elapsed-ms",elapsed.to_string()),("x-copied-annotations",copied.to_string()),("x-relocated-annotations",relocated.to_string())] {
                if let (Ok(name),Ok(value))=(header::HeaderName::from_bytes(key.as_bytes()),HeaderValue::from_str(&value)){response.headers_mut().insert(name,value);}
            }
            response
        }
        Ok(Err(error))=>error_response(StatusCode::UNPROCESSABLE_ENTITY,error),
        Err(error)=>error_response(StatusCode::INTERNAL_SERVER_ERROR,format!("Rust 筆記移轉工作中斷：{error}")),
    }
}

fn run_transfer(task_dir:&PathBuf,old_path:&PathBuf,new_path:&PathBuf,notes_path:&PathBuf)->Result<(Vec<u8>,u128,usize,usize),String>{
    let started=Instant::now();
    let report=run_mapping(old_path.clone(),new_path.clone())?;
    let mapping_path=task_dir.join("mapping.csv");
    write_report_csv(&mapping_path,&report)?;
    let output_path=task_dir.join("transferred.pdf");
    let worker=std::env::current_exe().map_err(|e|e.to_string())?.with_file_name(if cfg!(windows){"web_transfer_worker.exe"}else{"web_transfer_worker"});
    if !worker.is_file(){return Err(format!("Rust 轉移工作程式不存在：{}；請先執行 cargo build --bins",worker.display()))}
    let pdfium_path=std::env::var_os("NOTEBOOK_RUST_PDFIUM_PATH").map(PathBuf::from)
        .unwrap_or_else(||PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("vendor/pdfium/bin/pdfium.dll"));
    let child=std::process::Command::new(worker).args([new_path.as_os_str(),notes_path.as_os_str(),mapping_path.as_os_str(),output_path.as_os_str(),pdfium_path.as_os_str()]).output().map_err(|e|format!("啟動 Rust PDF 工作程式失敗：{e}"))?;
    if !child.status.success(){let stderr=String::from_utf8_lossy(&child.stderr);return Err(format!("Rust PDF 工作程式失敗：{}",stderr.trim()))}
    let numbers=String::from_utf8_lossy(&child.stdout);let mut parts=numbers.split_whitespace();
    let copied=parts.next().and_then(|s|s.parse().ok()).ok_or("Rust 工作程式沒有回報註解數")?;
    let relocated=parts.next().and_then(|s|s.parse().ok()).ok_or("Rust 工作程式沒有回報重新定位數")?;
    let bytes=std::fs::read(&output_path).map_err(|e|e.to_string())?;
    Ok((bytes,started.elapsed().as_millis(),copied,relocated))
}


async fn compare(mut multipart: Multipart) -> Response {
    let mut old: Option<Vec<u8>> = None;
    let mut new: Option<Vec<u8>> = None;
    loop {
        let field = match multipart.next_field().await {
            Ok(Some(field)) => field, Ok(None) => break,
            Err(error) => return error_response(StatusCode::BAD_REQUEST,format!("讀取上傳資料失敗：{error}")),
        };
        let name=field.name().unwrap_or_default().to_owned();
        if name!="old_pdf"&&name!="new_pdf"{continue}
        let bytes=match field.bytes().await {
            Ok(bytes) if !bytes.is_empty()&&bytes.len()<=MAX_FILE_BYTES=>bytes.to_vec(),
            Ok(bytes) if bytes.len()>MAX_FILE_BYTES=>return error_response(StatusCode::PAYLOAD_TOO_LARGE,"單一 PDF 不可超過 256 MB".into()),
            Ok(_)=>return error_response(StatusCode::BAD_REQUEST,"PDF 檔案是空的".into()),
            Err(error)=>return error_response(StatusCode::BAD_REQUEST,format!("讀取 PDF 失敗：{error}")),
        };
        if !bytes.starts_with(b"%PDF-"){return error_response(StatusCode::UNSUPPORTED_MEDIA_TYPE,"檔案不是有效的 PDF".into())}
        let target=if name=="old_pdf"{&mut old}else{&mut new};
        if target.replace(bytes).is_some(){return error_response(StatusCode::BAD_REQUEST,"每個欄位只能上傳一份 PDF".into())}
    }
    let (Some(old_bytes),Some(new_bytes))=(old,new) else{return error_response(StatusCode::BAD_REQUEST,"請同時選擇舊版和新版 PDF".into())};
    let task_dir=std::env::temp_dir().join(format!("notebook-rust-map-{}",Uuid::new_v4().simple()));
    if let Err(error)=fs::create_dir_all(&task_dir).await{return error_response(StatusCode::INTERNAL_SERVER_ERROR,error.to_string())}
    let old_path=task_dir.join("old.pdf");let new_path=task_dir.join("new.pdf");
    if let Err(error)=fs::write(&old_path,old_bytes).await{let _=fs::remove_dir_all(&task_dir).await;return error_response(StatusCode::INTERNAL_SERVER_ERROR,error.to_string())}
    if let Err(error)=fs::write(&new_path,new_bytes).await{let _=fs::remove_dir_all(&task_dir).await;return error_response(StatusCode::INTERNAL_SERVER_ERROR,error.to_string())}
    let result=tokio::task::spawn_blocking(move||run_mapping(old_path,new_path)).await;
    let _=fs::remove_dir_all(&task_dir).await;
    match result{Ok(Ok(report))=>(StatusCode::OK,Json(report)).into_response(),Ok(Err(error))=>error_response(StatusCode::UNPROCESSABLE_ENTITY,error),Err(error)=>error_response(StatusCode::INTERNAL_SERVER_ERROR,format!("Rust 比對工作中斷：{error}"))}
}

pub(crate) fn run_mapping(old_path:PathBuf,new_path:PathBuf)->Result<MappingReport,String>{
    let started=Instant::now();
    let result=notebook_rust::mapping::use_mapping(&old_path,&new_path).map_err(|e|e.to_string())?;
    let rows:Vec<MappingRow>=result.rows.iter().map(|r|MappingRow{old_page:r.old_page,new_page:r.new_page,similarity:Some(r.similarity),mode:r.mode.clone(),confidence:r.confidence,note:r.note}).collect();
    let unmatched:Vec<usize>=rows.iter().filter(|r|r.new_page.is_none()).map(|r|r.old_page).collect();
    let matched_pages=rows.len()-unmatched.len();
    Ok(MappingReport{engine:"Rust (Notebook-Flask mapping algorithm)",elapsed_ms:started.elapsed().as_millis(),old_total_pages:result.old_total,new_total_pages:result.new_total,matched_pages,unmatched_pages:unmatched,rows,inserted_pages:result.inserted_pages})
}

/// Write the mapping CSV in the original application's format.
pub(crate) fn write_report_csv(path:&std::path::Path,report:&MappingReport)->Result<(),String>{
    let rows:Vec<notebook_rust::mapping::MappingRow>=report.rows.iter().map(|r|notebook_rust::mapping::MappingRow{old_page:r.old_page,new_page:r.new_page,similarity:r.similarity.unwrap_or(0.0),mode:r.mode.clone(),confidence:r.confidence,note:r.note}).collect();
    notebook_rust::mapping::write_mapping_csv(path,&rows).map_err(|e|e.to_string())
}

fn error_response(status:StatusCode,message:String)->Response{(status,Json(ErrorBody{status:"error",message})).into_response()}
