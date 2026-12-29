use axum::{
    extract::{Form, State, Path as AxumPath},
    http::{header, HeaderMap, HeaderValue, StatusCode},
    response::{Html, IntoResponse, Redirect, Response},
    routing::{get, post},
    Json, Router,
};
use serde::{Deserialize, Serialize};
use std::{env, net::SocketAddr, time::Duration};
use tokio::net::TcpListener;

mod auth;
mod audit;
mod backup;
mod failure;
mod setup;
mod database;
mod web_mapping;
mod versions;
mod home;
mod documents;
mod mapping_records;
mod mapping_diff;
mod transfer_records;
mod task_queue;
mod accounts;
mod admin;
mod layout;
mod email;
mod verification;

#[derive(Clone)]
struct AppState {
    version: &'static str,
    session_key: Option<String>,
}

#[derive(Deserialize)]
struct LoginForm {
    username: String,
    password: String,
}

#[derive(Serialize)]
struct Health {
    status: &'static str,
    runtime: &'static str,
    version: &'static str,
}

#[derive(Serialize)]
struct Capabilities {
    application: &'static str,
    implementation: &'static str,
    authentication: &'static str,
    pdf_mapping: &'static str,
    annotation_transfer: &'static str,
    database: &'static str,
}

async fn health(State(state): State<AppState>) -> Json<Health> {
    Json(Health {
        status: "ok",
        runtime: "rust",
        version: state.version,
    })
}

async fn capabilities() -> Json<Capabilities> {
    Json(Capabilities {
        application: "Notebook-RUST",
        implementation: "rust",
        authentication: "available_test_only",
        pdf_mapping: "in_progress",
        annotation_transfer: "in_progress",
        database: if env::var_os("NOTEBOOK_RUST_DATABASE_URL").is_some() { "configured_test_only" } else { "not_configured" },
    })
}

async fn database_health() -> impl IntoResponse {
    match database::check_notebook_rust_test_db().await {
        Ok(()) => (StatusCode::OK, Json(serde_json::json!({"status": "ok", "database": "NotebookRust"}))).into_response(),
        Err(error) => {
            eprintln!("Rust test database check failed: {error}");
            (StatusCode::SERVICE_UNAVAILABLE, Json(serde_json::json!({"status": "unavailable", "database": "NotebookRust"}))).into_response()
        }
    }
}

#[derive(Deserialize)]
struct LoginQuery { error: Option<String>, notice: Option<String> }

const LOGIN_ERRORS: &[(&str, &str)] = &[
    ("invalid", "帳號或密碼錯誤"),
    ("unavailable", "登入服務暫時無法使用，請稍後再試"),
    ("config", "Rust 登入尚未設定。請設定 NOTEBOOK_RUST_SESSION_KEY。"),
];

async fn login_page(axum::extract::Query(query): axum::extract::Query<LoginQuery>) -> Html<String> {
    // Same markup as Flask's flashed login messages.
    let message = query.error.as_deref().and_then(|code| LOGIN_ERRORS.iter().find(|(c, _)| *c == code)).map(|(_, m)| *m);
    let notice = if query.notice.as_deref() == Some("reset") { "<div class=\"alert alert-success mt-4 py-2\" role=\"alert\">密碼已重設，請使用新密碼登入。</div>" } else { "" };
    let flash = message.map(|m| format!(r#"
                        <div class="mt-4">
                                <div class="alert alert-custom  d-flex align-items-center fade show" role="alert">
                                    <svg xmlns="http://www.w3.org/2000/svg" width="18" height="18" fill="currentColor" class="bi bi-exclamation-circle-fill me-2" viewBox="0 0 16 16">
                                        <path d="M16 8A8 8 0 1 1 0 8a8 8 0 0 1 16 0zM8 4a.905.905 0 0 0-.9.995l.35 3.507a.552.552 0 0 0 1.1 0l.35-3.507A.905.905 0 0 0 8 4zm.002 6a1 1 0 1 0 0 2 1 1 0 0 0 0-2z"/>
                                    </svg>
                                    <div>{}</div>
                                </div>
                        </div>"#, layout::escape(m))).unwrap_or_default();
    Html(include_str!("../templates/login.html").replace("<!--FLASH-->", &format!("{notice}{flash}")))
}

async fn login_submit(State(state): State<AppState>, Form(form): Form<LoginForm>) -> Response {
    let Some(secret) = state.session_key.as_deref() else {
        return Redirect::to("/login?error=config").into_response();
    };
    let username = form.username.trim();
    if username.is_empty() || form.password.is_empty() || username.len() > 254 || form.password.len() > 4096 {
        return Redirect::to("/login?error=invalid").into_response();
    }
    match auth::authenticate(username, &form.password).await {
        Ok(auth::Login::Success(user_id)) => {
            audit::write("auth_login_success", Some(user_id), serde_json::json!({"login_id": username, "status": "success"})).await;
            let now = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map(|d| d.as_secs()).unwrap_or(0);
            let Some(cookie) = auth::make_session_cookie(user_id, secret, now) else {
                return Redirect::to("/login?error=unavailable").into_response();
            };
            let start = if verification::should_suggest(user_id).await { "/profile?email_suggestion=1" } else { "/" };
            let mut response = Redirect::to(start).into_response();
            if let Ok(value) = HeaderValue::from_str(&cookie) {
                response.headers_mut().insert(header::SET_COOKIE, value);
                response
            } else {
                Redirect::to("/login?error=unavailable").into_response()
            }
        }
        Ok(failed) => {
            let (user_id, reason) = match failed { auth::Login::WrongPassword(id) => (Some(id), "密碼錯誤"), _ => (None, "帳號不存在") };
            audit::write("auth_login_failed", user_id, serde_json::json!({"login_id": username, "reason": reason})).await;
            Redirect::to("/login?error=invalid").into_response()
        }
        Err(error) => {
            eprintln!("Rust login failed: {error}");
            Redirect::to("/login?error=unavailable").into_response()
        }
    }
}

async fn logout(State(state): State<AppState>, headers: HeaderMap) -> Response {
    if let Some(uid) = layout::session_id(&state, &headers) {
        audit::write("auth_logout", Some(uid), serde_json::json!({})).await;
    }
    let mut response = Redirect::to("/login").into_response();
    response.headers_mut().insert(header::SET_COOKIE, HeaderValue::from_static(if auth::cookie_secure() { "nb_rust_session=; Path=/; HttpOnly; SameSite=Lax; Max-Age=0; Secure" } else { "nb_rust_session=; Path=/; HttpOnly; SameSite=Lax; Max-Age=0" }));
    response
}

async fn current_user(State(state): State<AppState>, headers: HeaderMap) -> Json<serde_json::Value> {
    let user_id = state.session_key.as_deref().and_then(|secret| {
        let cookie = headers.get(header::COOKIE)?.to_str().ok()?;
        let now = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).ok()?.as_secs();
        auth::session_user_id(cookie, secret, now)
    });
    Json(serde_json::json!({"authenticated": user_id.is_some(), "user_id": user_id.map(|id| id.to_string())}))
}

async fn index(State(state): State<AppState>, headers: HeaderMap) -> Response {
    let user = match layout::require_user(&state, &headers).await { Ok(user) => user, Err(response) => return response };
    layout::render(&user, "/", "首頁 - PDF筆記轉移", "    <link rel=\"stylesheet\" href=\"/static/css/index.css\">", include_str!("../templates/pages/index.html"))
}

async fn doc_version_page(State(state): State<AppState>, headers: HeaderMap) -> Response {
    let user = match layout::require_user(&state, &headers).await { Ok(user) => user, Err(response) => return response };
    layout::render(&user, "/docVersion", "文件版本 - PDF做筆記", "    <link rel=\"stylesheet\" href=\"/static/css/docVersion.css\">", include_str!("../templates/pages/docVersion.html"))
}

async fn mapping_page(State(state): State<AppState>, headers: HeaderMap) -> Response {
    let user = match layout::require_user(&state, &headers).await { Ok(user) => user, Err(response) => return response };
    layout::render(&user, "/mapping", "版本比對 - PDF做筆記", "    <link rel=\"stylesheet\" href=\"/static/css/mapping.css\">", include_str!("../templates/pages/mapping.html"))
}

async fn notes_page(State(state): State<AppState>, headers: HeaderMap) -> Response {
    let user = match layout::require_user(&state, &headers).await { Ok(user) => user, Err(response) => return response };
    layout::render(&user, "/notes", "筆記轉移 - PDF做筆記", "    <link rel=\"stylesheet\" href=\"/static/css/mapping.css\"> ", include_str!("../templates/pages/notes.html"))
}

async fn edit_page(State(state): State<AppState>, headers: HeaderMap) -> Response {
    let authenticated = state.session_key.as_deref().and_then(|secret| {
        let cookie = headers.get(header::COOKIE)?.to_str().ok()?;
        let now = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).ok()?.as_secs();
        auth::session_user_id(cookie, secret, now)
    }).is_some();
    if !authenticated { return Redirect::to("/login").into_response(); }
    Html(include_str!("../templates/edit.html")).into_response()
}

async fn static_file(AxumPath(path): AxumPath<String>) -> Response {
    use std::path::{Component, Path};
    if !Path::new(&path).components().all(|c| matches!(c, Component::Normal(_))) {return StatusCode::NOT_FOUND.into_response()}
    // Uploaded documents and notes also exist under static in legacy data.
    // Only expose application assets; document downloads require authorization.
    let mut components = Path::new(&path).components();
    let public_asset = match (components.next(), components.next()) {
        (Some(Component::Normal(first)), next) if first == "css" || first == "vendor" || first == "js" => next.is_some(),
        (Some(Component::Normal(first)), None) => first == "logo.png" || first == "logo.ico",
        _ => false,
    };
    if !public_asset { return StatusCode::NOT_FOUND.into_response(); }
    let root=notebook_rust::paths::root().join("static");
    let file=root.join(&path);
    let bytes=match tokio::fs::read(file).await {Ok(bytes)=>bytes,Err(_)=>return StatusCode::NOT_FOUND.into_response()};
    let mime=match Path::new(&path).extension().and_then(|v|v.to_str()).unwrap_or("").to_ascii_lowercase().as_str(){
        "css"=>"text/css; charset=utf-8","js"=>"text/javascript; charset=utf-8","png"=>"image/png","ico"=>"image/x-icon","woff"=>"font/woff","woff2"=>"font/woff2","ttf"=>"font/ttf","svg"=>"image/svg+xml",_=>"application/octet-stream"};
    ([(header::CONTENT_TYPE,HeaderValue::from_static(mime))],bytes).into_response()
}

async fn not_found() -> Response {
    (StatusCode::NOT_FOUND, [(header::CONTENT_TYPE, HeaderValue::from_static("text/plain; charset=utf-8"))], "Not found").into_response()
}

/// Flask's reader accepts unquoted values containing spaces, such as Gmail app
/// passwords; dotenvy stops at such a line and skips every setting after it.
fn quote_spaced_values(text: &str) -> String {
    text.trim_start_matches('\u{feff}').lines().map(|line| {
        let Some((key, value)) = line.split_once('=') else { return line.to_owned() };
        let value = value.trim();
        let plain = !value.starts_with(['"', '\'']) && !value.contains(['#', '\'']);
        if plain && !key.trim_start().starts_with('#') && value.contains(char::is_whitespace) { format!("{key}='{value}'") } else { line.to_owned() }
    }).collect::<Vec<_>>().join("\n")
}

/// A yes/no setting in .env; off unless it is there.
fn setting_on(name: &str) -> bool {
    env::var(name).is_ok_and(|v| matches!(v.trim().to_lowercase().as_str(), "1" | "true" | "yes" | "on"))
}

fn load_env() {
    let path = notebook_rust::paths::root().join(".env");
    if !path.is_file() { return; }
    match std::fs::read_to_string(&path) {
        // The error itself is not printed because it quotes the line, which may hold a password.
        Ok(text) => if dotenvy::from_read(quote_spaced_values(&text).as_bytes()).is_err() {
            eprintln!(".env has a line that cannot be read; the settings after it were ignored");
        },
        Err(error) => eprintln!("cannot read .env: {error}"),
    }
}

#[tokio::main]
async fn main() -> Result<(), Box<dyn std::error::Error>> {
    load_env();
    if env::args().nth(1).as_deref() == Some("--backup-now") { std::process::exit(if backup::run_and_report().await { 0 } else { 1 }); }
    if env::args().nth(1).as_deref() == Some("--init-database") { std::process::exit(setup::run(&env::args().nth(2).unwrap_or_else(|| "admin".to_owned())).await); }
    println!("{}", if email::Settings::from_env().can_send() { "E-mail: ready" } else { "E-mail: not configured (GMAIL_* in .env)" });
    let host = env::var("NOTEBOOK_RUST_HOST").unwrap_or_else(|_| "127.0.0.1".to_owned());
    let port = env::var("NOTEBOOK_RUST_PORT").ok().and_then(|s| s.parse::<u16>().ok()).unwrap_or(50003);
    let addr: SocketAddr = format!("{host}:{port}").parse()?;
    let state = AppState { version: env!("CARGO_PKG_VERSION"), session_key: env::var("NOTEBOOK_RUST_SESSION_KEY").ok().filter(|s| s.len() >= 32) };
    let app = Router::new()
        .route("/", get(index))
        .route("/edit", get(edit_page))
        .route("/admin/users", get(admin::users))
        .route("/admin/system_log", get(admin::logs))
        .route("/login", get(login_page).post(login_submit))
        .route("/logout", get(logout).post(logout))
        .route("/docVersion", get(doc_version_page))
        .route("/mapping", get(mapping_page))
        .route("/notes", get(notes_page))
        .route("/profile", get(accounts::profile).post(accounts::change_password))
        .route("/profile/email", post(verification::request_email))
        .route("/profile/email/verify", post(verification::verify_email))
        .route("/profile/email/resend", post(verification::resend_email))
        .route("/profile/email/unbind", post(verification::unbind_email))
        .route("/profile/email/dismiss-suggestion", post(verification::dismiss_suggestion))
        .route("/forgot-password", get(verification::forgot_page).post(verification::forgot_submit))
        .route("/reset-password", get(verification::reset_page).post(verification::reset_submit))
        .route("/admin/manage_user", post(accounts::manage_user))
        .route("/api/transfers", get(home::transfers))
        .route("/health", get(health))
        .route("/static/{*path}", get(static_file))
        .merge(web_mapping::routes())
        .merge(mapping_diff::routes())
        .merge(versions::routes())
        .merge(documents::routes())
        .merge(transfer_records::routes())
        .merge(task_queue::routes())
        .route("/api/capabilities", get(capabilities))
        .route("/api/me", get(current_user))
        .route("/api/home", get(home::data))
        .route("/api/profile/summary", get(home::profile_summary))
        .route("/api/mapping/history", get(home::mapping_history))
        .route("/api/mapping/history/{id}/publish", post(home::publish_mapping))
        .route("/api/mapping/history/{id}", axum::routing::delete(home::delete_mapping))
        .route("/api/mapping/history/{id}/csv", get(home::download_mapping))
        .route("/api/mapping/records", post(mapping_records::create))
        .route("/api/transfers/batch_download", post(home::batch_download))
        .route("/api/transfers/{id}", get(home::download_transfer).delete(home::delete_transfer))
        .route("/api/db/health", get(database_health))
        .fallback(not_found)
        .layer(axum::middleware::from_fn_with_state(state.clone(), audit::record))
        .with_state(state);
    let listener = TcpListener::bind(addr).await?;
    println!("Notebook-RUST listening on http://{addr}");
    tokio::spawn(task_queue::run());
    tokio::spawn(backup::run_daily());
    axum::serve(listener, app.into_make_service_with_connect_info::<SocketAddr>())
        .with_graceful_shutdown(async { tokio::signal::ctrl_c().await.ok(); task_queue::stop(); tokio::time::sleep(Duration::from_millis(50)).await; })
        .await?;
    // Do not wait for a running comparison; the next start repeats it.
    std::process::exit(0)
}

#[cfg(test)]
mod tests {
    #[test]
    fn values_with_spaces_do_not_stop_the_settings_file() {
        let text = super::quote_spaced_values("\u{feff}A=\"x y\"\r\n# note = a b\r\nB=abcd efgh ijkl\r\nC=1 # one\r\nD=2");
        let read: Vec<_> = dotenvy::from_read_iter(text.as_bytes()).map(|item| item.unwrap()).collect();
        let expected = [("A", "x y"), ("B", "abcd efgh ijkl"), ("C", "1"), ("D", "2")];
        assert_eq!(read, expected.map(|(k, v)| (k.to_owned(), v.to_owned())));
    }
}
