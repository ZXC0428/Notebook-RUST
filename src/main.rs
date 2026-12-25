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
mod database;
mod web_mapping;
mod versions;
mod home;
mod documents;
mod mapping_records;
mod transfer_records;
mod accounts;
mod admin;
mod layout;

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
        Ok(()) => (StatusCode::OK, Json(serde_json::json!({"status": "ok", "database": "NotebookRustTest"}))).into_response(),
        Err(error) => {
            eprintln!("Rust test database check failed: {error}");
            (StatusCode::SERVICE_UNAVAILABLE, Json(serde_json::json!({"status": "unavailable", "database": "NotebookRustTest"}))).into_response()
        }
    }
}

#[derive(Deserialize)]
struct LoginQuery { error: Option<String> }

const LOGIN_ERRORS: &[(&str, &str)] = &[
    ("invalid", "帳號或密碼錯誤"),
    ("unavailable", "登入服務暫時無法使用，請稍後再試"),
    ("config", "Rust 登入尚未設定。請設定 NOTEBOOK_RUST_SESSION_KEY。"),
];

async fn login_page(axum::extract::Query(query): axum::extract::Query<LoginQuery>) -> Html<String> {
    // Same markup as Flask's flashed login messages.
    let message = query.error.as_deref().and_then(|code| LOGIN_ERRORS.iter().find(|(c, _)| *c == code)).map(|(_, m)| *m);
    let flash = message.map(|m| format!(r#"
                        <div class="mt-4">
                                <div class="alert alert-custom  d-flex align-items-center fade show" role="alert">
                                    <svg xmlns="http://www.w3.org/2000/svg" width="18" height="18" fill="currentColor" class="bi bi-exclamation-circle-fill me-2" viewBox="0 0 16 16">
                                        <path d="M16 8A8 8 0 1 1 0 8a8 8 0 0 1 16 0zM8 4a.905.905 0 0 0-.9.995l.35 3.507a.552.552 0 0 0 1.1 0l.35-3.507A.905.905 0 0 0 8 4zm.002 6a1 1 0 1 0 0 2 1 1 0 0 0 0-2z"/>
                                    </svg>
                                    <div>{}</div>
                                </div>
                        </div>"#, layout::escape(m))).unwrap_or_default();
    Html(include_str!("../templates/login.html").replace("<!--FLASH-->", &flash))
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
        Ok(Some(user_id)) => {
            let now = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map(|d| d.as_secs()).unwrap_or(0);
            let Some(cookie) = auth::make_session_cookie(user_id, secret, now) else {
                return Redirect::to("/login?error=unavailable").into_response();
            };
            let mut response = Redirect::to("/").into_response();
            if let Ok(value) = HeaderValue::from_str(&cookie) {
                response.headers_mut().insert(header::SET_COOKIE, value);
                response
            } else {
                Redirect::to("/login?error=unavailable").into_response()
            }
        }
        Ok(None) => Redirect::to("/login?error=invalid").into_response(),
        Err(error) => {
            eprintln!("Rust login failed: {error}");
            Redirect::to("/login?error=unavailable").into_response()
        }
    }
}

async fn logout() -> Response {
    let mut response = Redirect::to("/login").into_response();
    response.headers_mut().insert(header::SET_COOKIE, HeaderValue::from_static("nb_rust_session=; Path=/; HttpOnly; SameSite=Lax; Max-Age=0"));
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

/// Flask polls this for queued background tasks. Rust runs mapping and transfer
/// within the request, so nothing is ever left processing.
async fn user_processing_tasks(State(state): State<AppState>, headers: HeaderMap) -> Response {
    if layout::session_id(&state, &headers).is_none() { return StatusCode::UNAUTHORIZED.into_response(); }
    Json(serde_json::json!({"mapping": [], "notes": []})).into_response()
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
    let root=Path::new(env!("CARGO_MANIFEST_DIR")).join("static");
    let file=root.join(&path);
    let bytes=match tokio::fs::read(file).await {Ok(bytes)=>bytes,Err(_)=>return StatusCode::NOT_FOUND.into_response()};
    let mime=match Path::new(&path).extension().and_then(|v|v.to_str()).unwrap_or("").to_ascii_lowercase().as_str(){
        "css"=>"text/css; charset=utf-8","js"=>"text/javascript; charset=utf-8","png"=>"image/png","ico"=>"image/x-icon","woff"=>"font/woff","woff2"=>"font/woff2","ttf"=>"font/ttf","svg"=>"image/svg+xml",_=>"application/octet-stream"};
    ([(header::CONTENT_TYPE,HeaderValue::from_static(mime))],bytes).into_response()
}

async fn not_found() -> Response {
    (StatusCode::NOT_FOUND, [(header::CONTENT_TYPE, HeaderValue::from_static("text/plain; charset=utf-8"))], "Not found").into_response()
}

#[tokio::main]
async fn main() -> Result<(), Box<dyn std::error::Error>> {
    let _ = dotenvy::dotenv();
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
        .route("/admin/manage_user", post(accounts::manage_user))
        .route("/api/user_processing_tasks", get(user_processing_tasks))
        .route("/api/transfers", get(home::transfers))
        .route("/health", get(health))
        .route("/static/{*path}", get(static_file))
        .merge(web_mapping::routes())
        .merge(versions::routes())
        .merge(documents::routes())
        .merge(transfer_records::routes())
        .route("/api/capabilities", get(capabilities))
        .route("/api/me", get(current_user))
        .route("/api/home", get(home::data))
        .route("/api/profile/summary", get(home::profile_summary))
        .route("/api/mapping/history", get(home::mapping_history))
        .route("/api/mapping/history/{id}/publish", post(home::publish_mapping))
        .route("/api/mapping/history/{id}", axum::routing::delete(home::delete_mapping))
        .route("/api/mapping/history/{id}/csv", get(home::download_mapping))
        .route("/api/mapping/records", post(mapping_records::create))
        .route("/api/transfers/{id}", get(home::download_transfer).delete(home::delete_transfer))
        .route("/api/db/health", get(database_health))
        .fallback(not_found)
        .with_state(state);
    let listener = TcpListener::bind(addr).await?;
    println!("Notebook-RUST listening on http://{addr}");
    axum::serve(listener, app)
        .with_graceful_shutdown(async { tokio::signal::ctrl_c().await.ok(); tokio::time::sleep(Duration::from_millis(50)).await; })
        .await?;
    Ok(())
}


