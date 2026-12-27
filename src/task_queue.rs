//! Comparisons and note transfers wait in `dbo.BackgroundTasks`, like Notebook-Flask,
//! but the server works through them itself: no separate worker has to be started.

use crate::{database::{self, SqlClient}, layout, mapping_records, transfer_records, AppState};
use axum::{extract::{Path, State}, http::{HeaderMap, StatusCode}, response::{IntoResponse, Response}, routing::get, Json, Router};
use serde_json::{json, Value};
use std::{sync::atomic::{AtomicBool, Ordering}, time::Duration};
use tokio::sync::Notify;

static NEW_TASK: Notify = Notify::const_new();
static STOPPING: AtomicBool = AtomicBool::new(false);

/// How often a task is started again after the server was closed in the middle of it.
const MAX_ATTEMPTS: i32 = 3;

pub fn routes() -> Router<AppState> {
    Router::new()
        .route("/api/user_processing_tasks", get(active))
        .route("/mapping/status/{id}", get(mapping_status))
        .route("/notes/status/{id}", get(note_status))
}

/// Tell the queue that a task was added.
pub fn wake() { NEW_TASK.notify_one(); }

/// The server is closing. A task cut off by this is not a failed one; the next start repeats it.
pub fn stop() { STOPPING.store(true, Ordering::SeqCst); }

struct Task { id: String, kind: String, payload: String }

/// Work through the queue, one task at a time, for as long as the server runs.
pub async fn run() {
    let mut last = String::new();
    loop {
        if let Err(error) = serve().await {
            if error != last { eprintln!("task queue: {error}"); }
            last = error;
        }
        tokio::time::sleep(Duration::from_secs(5)).await;
    }
}

async fn serve() -> Result<(), String> {
    let mut db = database::connect_test_database().await?;
    // Two servers on one database must not do the same work. The lock lasts as long as this connection.
    while !lock(&mut db).await? { tokio::time::sleep(Duration::from_secs(5)).await; }
    // Holding the lock, whatever is still marked as running was cut off.
    db.execute("UPDATE dbo.BackgroundTasks SET Status=CASE WHEN Attempts<@P1 THEN 'QUEUED' ELSE 'ERROR' END, \
        StartedAt=CASE WHEN Attempts<@P1 THEN NULL ELSE StartedAt END, FinishedAt=CASE WHEN Attempts<@P1 THEN NULL ELSE SYSDATETIMEOFFSET() END, \
        ErrorMessage=CASE WHEN Attempts<@P1 THEN NULL ELSE N'Interrupted too often' END WHERE Status='PROCESSING'", &[&MAX_ATTEMPTS])
        .await.map_err(|e| e.to_string())?;
    loop {
        let Some(task) = claim(&mut db).await? else {
            let _ = tokio::time::timeout(Duration::from_secs(5), NEW_TASK.notified()).await;
            continue;
        };
        let id = task.id.clone();
        // A task of its own, so that a panic ends only this piece of work.
        let result = tokio::spawn(process(task)).await.unwrap_or_else(|e| Err(e.to_string()));
        if result.is_err() {
            // Ctrl+C also reaches the PDF program, sometimes before this server notices it.
            tokio::time::sleep(Duration::from_millis(500)).await;
            if STOPPING.load(Ordering::SeqCst) { return Ok(()); }
        }
        finish(&mut db, &id, result.err()).await?;
    }
}

async fn process(task: Task) -> Result<(), String> {
    let payload: Value = serde_json::from_str(&task.payload).map_err(|e| e.to_string())?;
    match task.kind.as_str() {
        "mapping" => mapping_records::process(&task.id, &payload).await,
        "migration" => transfer_records::process(&task.id, &payload).await,
        other => Err(format!("unknown task type {other}")),
    }
}

async fn lock(db: &mut SqlClient) -> Result<bool, String> {
    let row = db.simple_query("DECLARE @r int; EXEC @r=sp_getapplock @Resource='NotebookRustTasks',@LockMode='Exclusive',@LockOwner='Session',@LockTimeout=0; SELECT @r AS Result")
        .await.map_err(|e| e.to_string())?.into_row().await.map_err(|e| e.to_string())?;
    Ok(row.and_then(|r| r.get::<i32, _>("Result")).is_some_and(|r| r >= 0))
}

async fn claim(db: &mut SqlClient) -> Result<Option<Task>, String> {
    let row = db.simple_query("WITH next AS (SELECT TOP 1 * FROM dbo.BackgroundTasks WITH (UPDLOCK, READPAST, ROWLOCK) WHERE Status='QUEUED' ORDER BY CreatedAt, TaskID) \
        UPDATE next SET Status='PROCESSING', StartedAt=SYSDATETIMEOFFSET(), Attempts=Attempts+1 OUTPUT inserted.TaskID, inserted.TaskType, inserted.PayloadJson")
        .await.map_err(|e| e.to_string())?.into_row().await.map_err(|e| e.to_string())?;
    let text = |row: &tiberius::Row, name: &str| row.get::<&str, _>(name).unwrap_or("").to_owned();
    Ok(row.map(|r| Task { id: text(&r, "TaskID"), kind: text(&r, "TaskType"), payload: text(&r, "PayloadJson") }))
}

async fn finish(db: &mut SqlClient, id: &str, error: Option<String>) -> Result<(), String> {
    if let Some(error) = &error { eprintln!("task {id}: {error}"); }
    let status = if error.is_some() { "ERROR" } else { "SUCCESS" };
    let error = error.map(|e| e.chars().take(4000).collect::<String>());
    db.execute("UPDATE dbo.BackgroundTasks SET Status=@P1, FinishedAt=SYSDATETIMEOFFSET(), ErrorMessage=@P2 WHERE TaskID=@P3", &[&status, &error, &id])
        .await.map_err(|e| e.to_string())?;
    Ok(())
}

/// The waiting and running tasks of the signed-in user; the page layout asks for them.
async fn active(State(state): State<AppState>, headers: HeaderMap) -> Response {
    let Some(user) = layout::session_id(&state, &headers) else { return StatusCode::UNAUTHORIZED.into_response() };
    let result = async {
        let mut db = database::connect_test_database().await?;
        let rows = db.query("SELECT TaskID, TaskType FROM dbo.BackgroundTasks WHERE UserID=@P1 AND Status IN ('QUEUED','PROCESSING')", &[&user])
            .await.map_err(|e| e.to_string())?.into_first_result().await.map_err(|e| e.to_string())?;
        let of = |kind: &str| rows.iter().filter(|r| r.get::<&str, _>("TaskType") == Some(kind)).filter_map(|r| r.get::<&str, _>("TaskID")).map(str::to_owned).collect::<Vec<_>>();
        Ok::<_, String>(json!({"mapping": of("mapping"), "notes": of("migration")}))
    }.await;
    answer(result.map(Some))
}

async fn mapping_status(State(state): State<AppState>, headers: HeaderMap, Path(id): Path<String>) -> Response {
    if layout::session_id(&state, &headers).is_none() { return StatusCode::UNAUTHORIZED.into_response(); }
    let result = async {
        let mut db = database::connect_test_database().await?;
        let row = db.query("SELECT M.Status AS Done, T.Status AS TaskStatus, CONVERT(nvarchar(40),T.StartedAt,126) AS Started, CONVERT(nvarchar(40),T.FinishedAt,126) AS Finished \
            FROM dbo.MappingRecord M LEFT JOIN dbo.BackgroundTasks T ON T.TaskID=M.RecordID WHERE M.RecordID=@P1", &[&id])
            .await.map_err(|e| e.to_string())?.into_row().await.map_err(|e| e.to_string())?;
        Ok::<_, String>(row.map(|r| {
            let done = r.get::<i32, _>("Done") == Some(1);
            json!({"success": true, "Status": done, "DiffPages": mapping_state(r.get("TaskStatus"), done), "StartedAt": r.get::<&str, _>("Started"), "FinishedAt": r.get::<&str, _>("Finished")})
        }))
    }.await;
    answer(result)
}

async fn note_status(State(state): State<AppState>, headers: HeaderMap, Path(id): Path<String>) -> Response {
    let Some(user) = layout::session_id(&state, &headers) else { return StatusCode::UNAUTHORIZED.into_response() };
    let result = async {
        let mut db = database::connect_test_database().await?;
        let row = db.query("SELECT H.ResultName, T.Status AS TaskStatus, CONVERT(nvarchar(40),T.StartedAt,126) AS Started, CONVERT(nvarchar(40),T.FinishedAt,126) AS Finished \
            FROM dbo.NoteTransferHistory H LEFT JOIN dbo.BackgroundTasks T ON T.TaskID=H.TransferID WHERE H.TransferID=@P1 AND H.UserID=@P2", &[&id, &user])
            .await.map_err(|e| e.to_string())?.into_row().await.map_err(|e| e.to_string())?;
        Ok::<_, String>(row.map(|r| json!({"success": true, "ResultName": note_result(r.get("TaskStatus"), r.get("ResultName").unwrap_or("")),
            "StartedAt": r.get::<&str, _>("Started"), "FinishedAt": r.get::<&str, _>("Finished")})))
    }.await;
    answer(result)
}

fn answer(result: Result<Option<Value>, String>) -> Response {
    match result {
        Ok(Some(data)) => Json(data).into_response(),
        Ok(None) => (StatusCode::NOT_FOUND, Json(json!({"success": false}))).into_response(),
        Err(error) => { eprintln!("task status: {error}"); StatusCode::SERVICE_UNAVAILABLE.into_response() }
    }
}

/// What the pages show for a comparison. Records made before the queue have no task.
pub fn mapping_state(task: Option<&str>, done: bool) -> &'static str {
    match task { Some("QUEUED") => "QUEUED", Some("PROCESSING") => "PROCESSING", Some("ERROR") => "ERROR", _ if done => "SUCCESS", _ => "ERROR" }
}

/// What the pages show for a transfer: its state, or the file name of the result.
pub fn note_result<'a>(task: Option<&'a str>, name: &'a str) -> &'a str {
    match task { Some(state @ ("QUEUED" | "PROCESSING" | "ERROR")) => state, _ => name }
}

#[cfg(test)]
mod tests {
    use super::{mapping_state, note_result};

    #[test]
    fn states_come_from_the_task_first() {
        assert_eq!(mapping_state(Some("QUEUED"), false), "QUEUED");
        assert_eq!(mapping_state(Some("PROCESSING"), true), "PROCESSING");
        assert_eq!(mapping_state(Some("SUCCESS"), true), "SUCCESS");
        assert_eq!(mapping_state(None, true), "SUCCESS");
        assert_eq!(mapping_state(None, false), "ERROR");
        assert_eq!(note_result(Some("PROCESSING"), "QUEUED"), "PROCESSING");
        assert_eq!(note_result(Some("ERROR"), "QUEUED"), "ERROR");
        assert_eq!(note_result(Some("SUCCESS"), "Move_a.pdf"), "Move_a.pdf");
        assert_eq!(note_result(None, "Move_a.pdf"), "Move_a.pdf");
    }
}
