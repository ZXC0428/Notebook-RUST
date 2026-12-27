//! E-mail binding and password reset, following Notebook-Flask's `modules/auth.py`.

use axum::{
    extract::{Form, Query, State},
    http::HeaderMap,
    response::{Html, IntoResponse, Redirect, Response},
};
use notebook_rust::password::{generate_password_hash, password_matches};
use serde::Deserialize;
use serde_json::json;
use uuid::Uuid;

use crate::{audit, database, email, layout::{self, escape}, AppState};

const MAX_CODE_ATTEMPTS: i32 = 5;
const VERIFY: &str = "verify_email";
const RESET: &str = "reset_password";

enum SendError { TooSoon, TooMany, Mail(&'static str), Database(String) }
impl From<String> for SendError { fn from(error: String) -> Self { SendError::Database(error) } }

fn valid_email(value: &str) -> bool {
    let Some((name, domain)) = value.split_once('@') else { return false };
    value.len() <= 254
        && !name.is_empty()
        && !domain.contains('@')
        && !value.chars().any(|c| c.is_whitespace() || c.is_control())
        && domain.rsplit_once('.').is_some_and(|(host, end)| !host.is_empty() && !end.is_empty())
}
fn valid_code(value: &str) -> bool { value.len() == 6 && value.bytes().all(|b| b.is_ascii_digit()) }

async fn hash(value: String) -> Result<String, String> {
    tokio::task::spawn_blocking(move || generate_password_hash(&value)).await.map_err(|e| e.to_string())
}

/// Invalidates earlier codes and sends one short-lived code.
async fn send_code(user: Uuid, purpose: &str, address: &str) -> Result<(), SendError> {
    let settings = email::Settings::from_env();
    if !settings.can_send() { return Err(SendError::Mail(email::NOT_CONFIGURED)); }
    let code = format!("{:06}", rand::random_range(0..1_000_000u32));
    let code_hash = hash(code.clone()).await?;
    let mut db = database::connect_test_database().await?;
    // Locking the user row makes simultaneous requests obey the limits one after another.
    let rows = db.query(
        "SET NOCOUNT ON; SET XACT_ABORT ON; DECLARE @state int=0,@lock int; BEGIN TRANSACTION; \
         SELECT @lock=1 FROM dbo.Users WITH (UPDLOCK,ROWLOCK) WHERE ID=@P1; \
         IF EXISTS (SELECT 1 FROM dbo.AccountVerificationCodes WHERE UserID=@P1 AND Purpose=@P2 AND CreatedAt>DATEADD(second,-@P5,SYSDATETIMEOFFSET())) SET @state=1; \
         ELSE IF (SELECT COUNT(*) FROM dbo.AccountVerificationCodes WHERE UserID=@P1 AND Purpose=@P2 AND CreatedAt>DATEADD(hour,-1,SYSDATETIMEOFFSET()))>=@P6 SET @state=2; \
         ELSE BEGIN \
           UPDATE dbo.AccountVerificationCodes SET UsedAt=SYSDATETIMEOFFSET() WHERE UserID=@P1 AND Purpose=@P2 AND UsedAt IS NULL; \
           INSERT INTO dbo.AccountVerificationCodes (UserID,Purpose,Email,CodeHash,ExpiresAt) VALUES (@P1,@P2,@P3,@P4,DATEADD(minute,@P7,SYSDATETIMEOFFSET())); \
         END; COMMIT TRANSACTION; SELECT @state AS State",
        &[&user, &purpose, &address, &code_hash, &settings.resend_seconds, &settings.max_per_hour, &settings.code_minutes],
    ).await.map_err(|e| e.to_string())?.into_first_result().await.map_err(|e| e.to_string())?;
    match rows.first().and_then(|r| r.get::<i32, _>("State")) {
        Some(0) => {}
        Some(1) => return Err(SendError::TooSoon),
        Some(2) => return Err(SendError::TooMany),
        _ => return Err(SendError::Database("no result for the new code".into())),
    }
    let subject = if purpose == VERIFY { "臺大醫院PDF做筆記－驗證碼" } else { "臺大醫院PDF做筆記－重設密碼驗證碼" };
    let body = format!("您的驗證碼為：{code}\n\n此驗證碼將於 {} 分鐘後失效，且只能使用一次。若不是您本人操作，請忽略此信件。", settings.code_minutes);
    if let Err(error) = email::send(&settings, address, subject, body).await {
        // A code that was not delivered must never remain usable.
        db.execute("UPDATE dbo.AccountVerificationCodes SET UsedAt=SYSDATETIMEOFFSET() WHERE UserID=@P1 AND Purpose=@P2 AND UsedAt IS NULL", &[&user, &purpose])
            .await.map_err(|e| e.to_string())?;
        return Err(SendError::Mail(error));
    }
    Ok(())
}

/// Returns the address the code was sent to when the code is right.
async fn consume_code(user: Uuid, purpose: &str, code: &str) -> Result<Option<String>, String> {
    let mut db = database::connect_test_database().await?;
    // The attempt is counted before checking, so parallel guesses cannot pass the limit.
    let rows = db.query(
        "UPDATE c SET Attempts=Attempts+1 OUTPUT inserted.CodeID,inserted.Email,inserted.CodeHash \
         FROM dbo.AccountVerificationCodes c WHERE c.CodeID=(SELECT TOP 1 CodeID FROM dbo.AccountVerificationCodes \
         WHERE UserID=@P1 AND Purpose=@P2 AND UsedAt IS NULL AND ExpiresAt>SYSDATETIMEOFFSET() ORDER BY CreatedAt DESC) AND c.Attempts<@P3",
        &[&user, &purpose, &MAX_CODE_ATTEMPTS],
    ).await.map_err(|e| e.to_string())?.into_first_result().await.map_err(|e| e.to_string())?;
    let Some(row) = rows.first() else { return Ok(None) };
    let Some(id) = row.get::<Uuid, _>("CodeID") else { return Ok(None) };
    let stored = row.get::<&str, _>("CodeHash").unwrap_or("").to_owned();
    let address = row.get::<&str, _>("Email").unwrap_or("").to_owned();
    let code = code.to_owned();
    let matches = tokio::task::spawn_blocking(move || password_matches(&stored, &code)).await.map_err(|e| e.to_string())?;
    if !matches { return Ok(None); }
    let used = db.execute("UPDATE dbo.AccountVerificationCodes SET UsedAt=SYSDATETIMEOFFSET() WHERE CodeID=@P1 AND UsedAt IS NULL", &[&id])
        .await.map_err(|e| e.to_string())?.total();
    Ok((used == 1).then_some(address))
}

// ---- E-mail binding ----

pub struct EmailState { pub bound: Option<String>, pub pending: Option<String> }

/// Flask keeps the address being verified in the session; here it is the one last sent a code.
pub async fn email_state(user: Uuid) -> Result<EmailState, String> {
    let mut db = database::connect_test_database().await?;
    let rows = db.query(
        "SELECT CASE WHEN EmailVerifiedAt IS NULL THEN NULL ELSE Email END AS Bound, \
         (SELECT TOP 1 Email FROM dbo.AccountVerificationCodes WHERE UserID=@P1 AND Purpose='verify_email' ORDER BY CreatedAt DESC) AS Pending \
         FROM dbo.Users WHERE ID=@P1", &[&user],
    ).await.map_err(|e| e.to_string())?.into_first_result().await.map_err(|e| e.to_string())?;
    let text = |name: &str| rows.first().and_then(|r| r.get::<&str, _>(name)).map(str::to_owned);
    Ok(EmailState { bound: text("Bound"), pending: text("Pending") })
}

fn profile(query: &str) -> Response { Redirect::to(&format!("/profile?{query}")).into_response() }
fn database_error(error: impl std::fmt::Display) -> Response { eprintln!("e-mail binding: {error}"); profile("msg=email_database") }

#[derive(Deserialize)]
pub struct EmailForm { #[serde(default)] email: String }
#[derive(Deserialize)]
pub struct CodeForm { #[serde(default)] code: String }

async fn request_code(user: Uuid, address: &str, action: &str, on_error: &str) -> Response {
    match send_code(user, VERIFY, address).await {
        Ok(()) => {
            audit::write(action, Some(user), json!({})).await;
            profile("msg=email_sent&verify_email=1")
        }
        Err(SendError::TooSoon) => profile(&format!("msg=email_wait{on_error}")),
        Err(SendError::TooMany) => profile(&format!("msg=email_limit{on_error}")),
        Err(SendError::Mail(email::NOT_CONFIGURED)) => profile(&format!("msg=email_unconfigured{on_error}")),
        Err(SendError::Mail(_)) => profile(&format!("msg=email_failed{on_error}")),
        Err(SendError::Database(error)) => database_error(error),
    }
}

pub async fn request_email(State(state): State<AppState>, headers: HeaderMap, Form(form): Form<EmailForm>) -> Response {
    let user = match layout::require_user(&state, &headers).await { Ok(user) => user, Err(response) => return response };
    let address = form.email.trim().to_lowercase();
    if !valid_email(&address) { return profile("msg=email_invalid"); }
    match email_state(user.id).await {
        Ok(state) if state.bound.as_deref().is_some_and(|b| b.trim().to_lowercase() == address) => return profile("msg=email_already"),
        Ok(_) => {}
        Err(error) => return database_error(error),
    }
    request_code(user.id, &address, "auth_email_verification_requested", "").await
}

pub async fn resend_email(State(state): State<AppState>, headers: HeaderMap) -> Response {
    let user = match layout::require_user(&state, &headers).await { Ok(user) => user, Err(response) => return response };
    match email_state(user.id).await {
        Ok(EmailState { pending: Some(address), .. }) => request_code(user.id, &address, "auth_email_verification_resent", "&verify_email=1").await,
        Ok(_) => profile("msg=email_missing"),
        Err(error) => database_error(error),
    }
}

pub async fn verify_email(State(state): State<AppState>, headers: HeaderMap, Form(form): Form<CodeForm>) -> Response {
    let user = match layout::require_user(&state, &headers).await { Ok(user) => user, Err(response) => return response };
    let code = form.code.trim();
    if !valid_code(code) { return profile("msg=email_code&verify_email=1"); }
    let result = async {
        let Some(address) = consume_code(user.id, VERIFY, code).await? else { return Ok(None) };
        let had_email = email_state(user.id).await?.bound.is_some();
        let mut db = database::connect_test_database().await?;
        db.execute("UPDATE dbo.Users SET Email=@P1,EmailVerifiedAt=SYSDATETIMEOFFSET() WHERE ID=@P2", &[&address, &user.id]).await.map_err(|e| e.to_string())?;
        Ok::<_, String>(Some(had_email))
    }.await;
    match result {
        Ok(None) => profile("msg=email_code&verify_email=1"),
        Ok(Some(had_email)) => {
            audit::write("auth_email_verified", Some(user.id), json!({})).await;
            profile(if had_email { "msg=email_bound" } else { "msg=email_bound&email_bound=1" })
        }
        Err(error) => database_error(error),
    }
}

pub async fn unbind_email(State(state): State<AppState>, headers: HeaderMap) -> Response {
    let user = match layout::require_user(&state, &headers).await { Ok(user) => user, Err(response) => return response };
    let result = async {
        let mut db = database::connect_test_database().await?;
        db.execute(
            "SET XACT_ABORT ON; BEGIN TRANSACTION; UPDATE dbo.Users SET Email=NULL,EmailVerifiedAt=NULL WHERE ID=@P1; \
             UPDATE dbo.AccountVerificationCodes SET UsedAt=SYSDATETIMEOFFSET() WHERE UserID=@P1 AND UsedAt IS NULL; COMMIT TRANSACTION",
            &[&user.id],
        ).await.map_err(|e| e.to_string())
    }.await;
    if let Err(error) = result { return database_error(error); }
    audit::write("auth_email_unbound", Some(user.id), json!({})).await;
    profile("msg=email_unbound")
}

pub async fn dismiss_suggestion(State(state): State<AppState>, headers: HeaderMap) -> Response {
    let user = match layout::require_user(&state, &headers).await { Ok(user) => user, Err(response) => return response };
    let result = async {
        let mut db = database::connect_test_database().await?;
        db.execute("UPDATE dbo.Users SET EmailPromptDismissedAt=SYSDATETIMEOFFSET() WHERE ID=@P1", &[&user.id]).await.map_err(|e| e.to_string())
    }.await;
    if let Err(error) = result { return database_error(error); }
    audit::write("auth_email_suggestion_dismissed", Some(user.id), json!({})).await;
    Redirect::to("/").into_response()
}

/// Whether to suggest binding an address right after signing in. Never blocks a login.
pub async fn should_suggest(user: Uuid) -> bool {
    if !email::Settings::from_env().suggest_binding { return false; }
    let result = async {
        let mut db = database::connect_test_database().await?;
        let rows = db.query("SELECT 1 FROM dbo.Users WHERE ID=@P1 AND EmailVerifiedAt IS NULL AND EmailPromptDismissedAt IS NULL AND LOWER(LTRIM(RTRIM(COALESCE(Position,''))))<>'admin'", &[&user])
            .await.map_err(|e| e.to_string())?.into_first_result().await.map_err(|e| e.to_string())?;
        Ok::<_, String>(!rows.is_empty())
    }.await;
    result.unwrap_or_else(|error| { eprintln!("e-mail suggestion: {error}"); false })
}

// ---- Forgotten password ----

#[derive(Deserialize)]
pub struct ForgotQuery { msg: Option<String> }
#[derive(Deserialize)]
pub struct ForgotForm { #[serde(default)] user_id: String }
#[derive(Deserialize)]
pub struct ResetQuery { #[serde(default)] user_id: String, #[serde(default)] code_sent: String }
#[derive(Deserialize)]
pub struct ResetForm {
    #[serde(default)] user_id: String,
    #[serde(default)] code: String,
    #[serde(default)] new_password: String,
    #[serde(default)] confirm_password: String,
}

fn alert(message: &str) -> String {
    if message.is_empty() { String::new() } else { format!("<div class=\"alert alert-danger mt-4 py-2\" role=\"alert\">{}</div>", escape(message)) }
}

pub async fn forgot_page(Query(query): Query<ForgotQuery>) -> Html<String> {
    let message = match query.msg.as_deref() {
        Some("unbound") => "此帳號目前無法自行重設密碼，因無綁定 Email，請聯絡資訊室協助更改密碼。".to_owned(),
        Some("wait") => wait_message(),
        Some("limit") => TOO_MANY.to_owned(),
        Some("failed") => "目前無法寄送驗證碼，請稍後再試或聯絡資訊室協助處理。".to_owned(),
        _ => String::new(),
    };
    Html(include_str!("../templates/forgot_password.html").replace("<!--FLASH-->", &alert(&message)))
}

pub const TOO_MANY: &str = "此帳號目前寄送驗證碼次數過多，請 1 小時後再試。";
pub fn wait_message() -> String { format!("請於 {} 秒後再重新寄送驗證碼。", email::Settings::from_env().resend_seconds) }

async fn account(user_id: &str) -> Result<Option<(Uuid, Option<String>)>, String> {
    let mut db = database::connect_test_database().await?;
    let rows = db.query("SELECT TOP 1 ID,CASE WHEN EmailVerifiedAt IS NULL THEN NULL ELSE Email END AS Email FROM dbo.Users WHERE UserID=@P1", &[&user_id])
        .await.map_err(|e| e.to_string())?.into_first_result().await.map_err(|e| e.to_string())?;
    Ok(rows.first().and_then(|r| Some((r.get::<Uuid, _>("ID")?, r.get::<&str, _>("Email").map(str::to_owned)))))
}

pub async fn forgot_submit(Form(form): Form<ForgotForm>) -> Response {
    let user_id = form.user_id.trim();
    let back = |code: &str| Redirect::to(&format!("/forgot-password?msg={code}")).into_response();
    let (id, address) = match account(user_id).await {
        Ok(Some((id, Some(address)))) => (id, address),
        Ok(_) => return back("unbound"),
        Err(error) => { eprintln!("forgot password: {error}"); return back("failed") }
    };
    match send_code(id, RESET, &address).await {
        Ok(()) => {
            audit::write("auth_password_reset_requested", Some(id), json!({})).await;
            let user_id: String = user_id.bytes().map(|b| if b.is_ascii_alphanumeric() { (b as char).to_string() } else { format!("%{b:02X}") }).collect();
            Redirect::to(&format!("/reset-password?user_id={user_id}&code_sent=1")).into_response()
        }
        Err(SendError::TooSoon) => back("wait"),
        Err(SendError::TooMany) => back("limit"),
        Err(SendError::Mail(_)) => back("failed"),
        Err(SendError::Database(error)) => { eprintln!("forgot password: {error}"); back("failed") }
    }
}

fn reset_html(user_id: &str, code_sent: bool, message: &str) -> Html<String> {
    let sent = if code_sent { "<div class=\"alert alert-success py-2 small\">驗證碼已寄出，請至已綁定的 Email 查看。</div>" } else { "" };
    Html(include_str!("../templates/reset_password.html")
        .replace("<!--SENT-->", sent)
        .replace("<!--FLASH-->", &alert(message))
        .replace("{{USER_ID}}", &escape(user_id)))
}

pub async fn reset_page(Query(query): Query<ResetQuery>) -> Html<String> {
    reset_html(&query.user_id, query.code_sent == "1", "")
}

pub async fn reset_submit(Form(form): Form<ResetForm>) -> Response {
    let user_id = form.user_id.trim();
    let again = |message: &str| reset_html(user_id, false, message).into_response();
    if form.new_password.is_empty() || form.new_password != form.confirm_password { return again("請輸入新密碼，且兩次輸入必須一致。"); }
    if form.new_password.len() > 4096 { return again("新密碼過長。"); }
    let code = form.code.trim();
    let result = async {
        if !valid_code(code) { return Ok(None) }
        let Some((id, _)) = account(user_id).await? else { return Ok(None) };
        // Hashed first, so a failure here does not use up the code.
        let password = hash(form.new_password.clone()).await?;
        if consume_code(id, RESET, code).await?.is_none() { return Ok(None) }
        let mut db = database::connect_test_database().await?;
        db.execute("UPDATE dbo.Users SET [Password]=@P1 WHERE ID=@P2", &[&password, &id]).await.map_err(|e| e.to_string())?;
        Ok::<_, String>(Some(id))
    }.await;
    match result {
        Ok(Some(id)) => {
            audit::write("auth_password_reset_completed", Some(id), json!({})).await;
            Redirect::to("/login?notice=reset").into_response()
        }
        Ok(None) => again("驗證碼無效、已過期或輸入次數過多。"),
        Err(error) => { eprintln!("reset password: {error}"); again("密碼尚未更新，請稍後再試。") }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn email_and_code_formats() {
        for good in ["a@example.com", "a.b+c@mail.example.org"] { assert!(valid_email(good), "{good}"); }
        for bad in ["", "a", "a@b", "@example.com", "a@.com", "a@example.", "a@b@c.com", "a b@example.com", "a@example.com\r\nBcc:x"] { assert!(!valid_email(bad), "{bad}"); }
        assert!(valid_code("012345"));
        for bad in ["12345", "1234567", "12345a", "１２３４５６"] { assert!(!valid_code(bad), "{bad}"); }
    }
}
