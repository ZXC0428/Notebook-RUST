//! Account pages and actions, following Notebook-Flask's `modules/auth.py`:
//! the profile page (with password change) and `/admin/manage_user`.
//! E-mail binding and password reset are in `verification.rs`.

use axum::{
    extract::{Form, Query, State},
    http::{HeaderMap, StatusCode},
    response::{IntoResponse, Redirect, Response},
    Json,
};
use notebook_rust::password::{generate_password_hash, password_matches};
use serde::Deserialize;
use uuid::Uuid;

use crate::{admin, audit, database::{self, SqlClient}, layout, verification, AppState};

async fn hash_password(password: String) -> Result<String, String> {
    tokio::task::spawn_blocking(move || generate_password_hash(&password)).await.map_err(|e| e.to_string())
}

// ---- Profile ----

#[derive(Deserialize)]
pub struct ProfileQuery { msg: Option<String>, verify_email: Option<String>, email_bound: Option<String>, email_suggestion: Option<String> }

#[derive(Deserialize)]
pub struct PasswordForm {
    #[serde(default)] current_password: String,
    #[serde(default)] new_password: String,
    #[serde(default)] confirm_password: String,
}

const PROFILE_MESSAGES: &[(&str, &str, &str)] = &[
    ("updated", "alert-success", "密碼已更新。"),
    ("incomplete", "alert-danger", "請完整填寫所有密碼欄位。"),
    ("mismatch", "alert-danger", "新密碼與確認密碼不一致。"),
    ("current", "alert-danger", "目前密碼不正確。"),
    ("unavailable", "alert-danger", "密碼尚未更新，請稍後再試。"),
    ("email_sent", "alert-success", "驗證碼已寄至 {email}，請至信箱查看；先前的驗證碼已失效。"),
    ("email_already", "alert-success", "此 Email 已完成綁定，無需再次驗證。"),
    ("email_bound", "alert-success", "Email 已完成綁定。"),
    ("email_unbound", "alert-success", "Email 已取消綁定。"),
    ("email_invalid", "alert-danger", "請輸入有效的 Email。"),
    ("email_missing", "alert-danger", "請先輸入要綁定的 Email。"),
    ("email_code", "alert-danger", "驗證碼無效、已過期或輸入次數過多。"),
    ("email_wait", "alert-danger", "{wait}"),
    ("email_limit", "alert-danger", verification::TOO_MANY),
    ("email_unconfigured", "alert-danger", crate::email::NOT_CONFIGURED),
    ("email_failed", "alert-danger", crate::email::UNAVAILABLE),
    ("email_database", "alert-danger", "資料庫暫時無法使用，請稍後再試。"),
];

pub async fn profile(State(state): State<AppState>, headers: HeaderMap, Query(query): Query<ProfileQuery>) -> Response {
    let user = match layout::require_user(&state, &headers).await { Ok(user) => user, Err(response) => return response };
    let email = match verification::email_state(user.id).await {
        Ok(email) => email,
        Err(error) => { eprintln!("profile e-mail: {error}"); return StatusCode::SERVICE_UNAVAILABLE.into_response() }
    };
    let message = query.msg.as_deref().and_then(|code| PROFILE_MESSAGES.iter().find(|(c, _, _)| *c == code));
    let alert = message
        .map(|(_, class, text)| {
            let text = text.replace("{wait}", &verification::wait_message()).replace("{email}", &layout::escape(email.pending.as_deref().unwrap_or("您的信箱")));
            format!("<div class=\"alert {class} py-2\" role=\"alert\">{text}</div>")
        })
        .unwrap_or_default();
    let show_form = message.is_some_and(|(code, _, _)| matches!(*code, "incomplete" | "mismatch" | "current" | "unavailable"));
    let verifying = query.verify_email.is_some() && email.pending.is_some();
    let bound = email.bound.as_deref().map(layout::escape);
    let email_status = bound.as_ref().map(|e| format!("{e} <span class=\"badge text-bg-success ms-1\">已驗證</span>")).unwrap_or_else(|| "尚未綁定".to_owned());
    let or_dash = |v: &str| if v.is_empty() { "-".to_owned() } else { layout::escape(v) };
    let mut page = include_str!("../templates/pages/profile.html").to_owned();
    for (name, keep) in [
        ("EMAIL_VERIFY", verifying),
        ("EMAIL_BOUND", !verifying && bound.is_some()),
        ("EMAIL_NONE", !verifying && bound.is_none()),
        ("EMAIL_DONE", query.email_bound.is_some() && bound.is_some()),
        ("EMAIL_SUGGEST", query.email_suggestion.is_some()),
    ] { page = layout::conditional(&page, name, keep); }
    let page = page
        .replace("{{P_EMAIL_STATUS}}", &email_status)
        .replace("{{P_EMAIL}}", bound.as_deref().unwrap_or(""))
        .replace("{{P_SHOW}}", if show_form { "show" } else { "" })
        .replace("{{P_EXPANDED}}", if show_form { "true" } else { "false" })
        .replace("{{P_ALERT}}", &alert)
        .replace("{{P_NAME}}", &or_dash(&user.name))
        .replace("{{P_USER_ID}}", &or_dash(&user.user_id))
        .replace("{{P_POSITION}}", &or_dash(&user.position))
        .replace("{{P_LOCATION}}", &or_dash(&user.location));
    layout::render(&user, "/profile", "使用者資訊 - PDF做筆記", "", &page)
}

pub async fn change_password(State(state): State<AppState>, headers: HeaderMap, Form(form): Form<PasswordForm>) -> Response {
    let user = match layout::require_user(&state, &headers).await { Ok(user) => user, Err(response) => return response };
    let back = |code: &str| Redirect::to(&format!("/profile?msg={code}")).into_response();
    if form.current_password.is_empty() || form.new_password.is_empty() || form.confirm_password.is_empty() { return back("incomplete"); }
    if form.new_password != form.confirm_password { return back("mismatch"); }
    if form.new_password.len() > 4096 { return back("unavailable"); }
    let result = async {
        let mut db = database::connect_test_database().await?;
        let rows = db.query("SELECT [Password] FROM dbo.Users WHERE ID=@P1", &[&user.id]).await.map_err(|e| e.to_string())?
            .into_first_result().await.map_err(|e| e.to_string())?;
        let stored = rows.first().and_then(|r| r.get::<&str, _>(0)).unwrap_or("").to_owned();
        if stored.is_empty() || !password_matches(&stored, &form.current_password) {
            audit::write("auth_change_password_failed", Some(user.id), serde_json::json!({"reason": "current_password_incorrect"})).await;
            return Ok::<_, String>("current");
        }
        let hash = hash_password(form.new_password).await?;
        db.execute("UPDATE dbo.Users SET [Password]=@P1 WHERE ID=@P2", &[&hash, &user.id]).await.map_err(|e| e.to_string())?;
        audit::write("auth_change_password", Some(user.id), serde_json::json!({"status": "success"})).await;
        Ok("updated")
    }.await;
    match result {
        Ok(code) => back(code),
        Err(error) => { eprintln!("change password: {error}"); back("unavailable") }
    }
}

// ---- User management (Admin only) ----

#[derive(Deserialize)]
pub struct ManageUser {
    action: String,
    #[serde(default)] id: String,
    #[serde(default)] user_id: String,
    #[serde(default)] name: String,
    #[serde(default)] password: String,
    #[serde(default)] position: String,
    #[serde(default)] location: String,
}

type Outcome = Result<&'static str, (StatusCode, String)>;

fn refuse<T>(status: StatusCode, message: impl Into<String>) -> Result<T, (StatusCode, String)> { Err((status, message.into())) }
fn failed(error: impl std::fmt::Display) -> (StatusCode, String) {
    eprintln!("manage user: {error}");
    (StatusCode::SERVICE_UNAVAILABLE, "資料庫無法使用，請稍後再試。".to_owned())
}

fn check_fields(input: &ManageUser) -> Result<(), (StatusCode, String)> {
    if input.user_id.is_empty() || input.name.is_empty() { return refuse(StatusCode::BAD_REQUEST, "編號與姓名為必填"); }
    if input.user_id.chars().count() > 100 || input.name.chars().count() > 100 || input.location.chars().count() > 100 {
        return refuse(StatusCode::BAD_REQUEST, "編號、姓名與地點最多 100 個字");
    }
    if input.password.len() > 4096 { return refuse(StatusCode::BAD_REQUEST, "密碼過長"); }
    if !admin::is_position(&input.position) { return refuse(StatusCode::BAD_REQUEST, "請選擇職位"); }
    Ok(())
}

pub async fn manage_user(State(state): State<AppState>, headers: HeaderMap, Json(mut input): Json<ManageUser>) -> Response {
    let reply = |status: StatusCode, success: bool, message: &str| (status, Json(serde_json::json!({"success": success, "message": message}))).into_response();
    if layout::session_id(&state, &headers).is_none() { return reply(StatusCode::UNAUTHORIZED, false, "請先登入"); }
    let actor = match layout::require_user(&state, &headers).await { Ok(user) => user, Err(_) => return reply(StatusCode::UNAUTHORIZED, false, "請重新登入") };
    if !actor.is_admin() { return reply(StatusCode::FORBIDDEN, false, "權限不足"); }
    // The login form trims the account name, so a stored space could never match.
    input.user_id = input.user_id.trim().to_owned();
    input.name = input.name.trim().to_owned();
    input.location = input.location.trim().to_owned();

    let mut db = match database::connect_test_database().await { Ok(db) => db, Err(error) => { let (s, m) = failed(error); return reply(s, false, &m) } };
    let outcome = match input.action.as_str() {
        "add" => add(&mut db, &input).await,
        "edit" => edit(&mut db, &input).await,
        "delete" => delete(&mut db, &input, actor.id).await,
        _ => refuse(StatusCode::BAD_REQUEST, "不支援的操作"),
    };
    match outcome {
        Ok(message) => reply(StatusCode::OK, true, message),
        Err((status, message)) => reply(status, false, &message),
    }
}

async fn add(db: &mut SqlClient, input: &ManageUser) -> Outcome {
    check_fields(input)?;
    if input.password.is_empty() { return refuse(StatusCode::BAD_REQUEST, "請設定密碼"); }
    let hash = hash_password(input.password.clone()).await.map_err(failed)?;
    let added = db.execute(
        "INSERT INTO dbo.Users (UserID,Name,[Password],Position,Location) SELECT @P1,@P2,@P3,@P4,@P5 WHERE NOT EXISTS (SELECT 1 FROM dbo.Users WHERE UserID=@P1)",
        &[&input.user_id, &input.name, &hash, &input.position, &input.location],
    ).await.map_err(failed)?.total();
    if added == 0 { return refuse(StatusCode::BAD_REQUEST, format!("編號 {} 已存在", input.user_id)); }
    Ok("Add Successful")
}

fn target(input: &ManageUser) -> Result<Uuid, (StatusCode, String)> {
    Uuid::parse_str(&input.id).or_else(|_| refuse(StatusCode::BAD_REQUEST, "找不到使用者"))
}

async fn edit(db: &mut SqlClient, input: &ManageUser) -> Outcome {
    let id = target(input)?;
    check_fields(input)?;
    // An empty password keeps the present one.
    let hash = if input.password.is_empty() { None } else { Some(hash_password(input.password.clone()).await.map_err(failed)?) };
    let duplicate = db.query("SELECT 1 FROM dbo.Users WHERE UserID=@P1 AND ID<>@P2", &[&input.user_id, &id]).await.map_err(failed)?
        .into_first_result().await.map_err(failed)?;
    if !duplicate.is_empty() { return refuse(StatusCode::BAD_REQUEST, format!("編號 {} 已存在", input.user_id)); }
    let changed = db.execute(
        "UPDATE dbo.Users SET Name=@P1,Position=@P2,Location=@P3,UserID=@P4,[Password]=COALESCE(@P5,[Password]) WHERE ID=@P6",
        &[&input.name, &input.position, &input.location, &input.user_id, &hash, &id],
    ).await.map_err(failed)?.total();
    if changed == 0 { return refuse(StatusCode::NOT_FOUND, "找不到使用者"); }
    Ok("Update Successful!")
}

/// As in Flask, an account that owns shared records cannot be deleted;
/// otherwise its uploaded documents and notes are removed with it.
async fn delete(db: &mut SqlClient, input: &ManageUser, actor: Uuid) -> Outcome {
    let id = target(input)?;
    if id == actor { return refuse(StatusCode::BAD_REQUEST, "無法刪除目前正在登入的帳號。"); }
    let mut related = Vec::new();
    for (label, table, column) in [
        ("文件版本", "DocVersion", "Uploader"),
        ("版本比對紀錄", "MappingRecord", "Creator"),
        ("筆記轉移紀錄", "NoteTransferHistory", "UserID"),
        ("背景任務", "BackgroundTasks", "UserID"),
    ] {
        let rows = db.query(format!("SELECT TOP 1 1 FROM dbo.{table} WHERE {column}=@P1"), &[&id]).await.map_err(failed)?
            .into_first_result().await.map_err(failed)?;
        if !rows.is_empty() { related.push(label); }
    }
    if !related.is_empty() {
        return refuse(StatusCode::CONFLICT, format!("此帳號已有{}，為避免遺失資料，無法直接刪除。", related.join("、")));
    }
    // One batch: either every row goes or none does.
    let rows = db.query(
        "SET NOCOUNT ON; SET XACT_ABORT ON; BEGIN TRANSACTION; \
         DECLARE @docs TABLE (DocID nvarchar(64)); DECLARE @n int; \
         DELETE FROM dbo.Documents OUTPUT deleted.DocID INTO @docs WHERE User_ID=@P1; \
         DELETE FROM dbo.AccountVerificationCodes WHERE UserID=@P1; \
         DELETE FROM dbo.Users WHERE ID=@P1; SET @n=@@ROWCOUNT; COMMIT TRANSACTION; \
         SELECT @n AS Removed,DocID FROM (SELECT 1 AS x) one LEFT JOIN @docs ON 1=1",
        &[&id],
    ).await.map_err(failed)?.into_first_result().await.map_err(failed)?;
    if rows.first().and_then(|r| r.get::<i32, _>("Removed")).unwrap_or(0) == 0 { return refuse(StatusCode::NOT_FOUND, "找不到使用者"); }
    let tasks = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("tasks");
    for row in &rows {
        // Files are named after the document's UUID; anything else is left alone.
        let Some(doc) = row.get::<&str, _>("DocID").filter(|d| Uuid::parse_str(d).is_ok()) else { continue };
        let _ = tokio::fs::remove_file(tasks.join("uploads").join(format!("{doc}.pdf"))).await;
        let _ = tokio::fs::remove_file(tasks.join("annotation").join(format!("{doc}.json"))).await;
    }
    Ok("Delete Successful")
}
