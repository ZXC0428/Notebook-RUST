//! System log, following Notebook-Flask's `modules/audit.py`: the same table,
//! action names and masking, so both versions' logs read alike.

use axum::{
    body::{to_bytes, Body},
    extract::{ConnectInfo, MatchedPath, Request, State},
    http::{header, HeaderMap, Method},
    middleware::Next,
    response::Response,
};
use serde_json::{json, Value};
use std::net::{IpAddr, SocketAddr};
use uuid::Uuid;

use crate::{database, layout, AppState};

const SENSITIVE: &[&str] = &["password", "pwd", "token", "secret", "code", "verification_code"];
/// Notes can be many megabytes; only ordinary form-sized JSON is copied into the log.
const MAX_JSON_BYTES: usize = 64 * 1024;

tokio::task_local! { static REMOTE_ADDR: Option<String>; }

/// Attached to a response by upload handlers, whose multipart body is not readable here.
#[derive(Clone)]
pub struct Files(pub String);

fn sanitize(value: Value) -> Value {
    match value {
        Value::Object(map) => Value::Object(map.into_iter().map(|(key, item)| {
            let hidden = SENSITIVE.contains(&key.to_lowercase().as_str());
            let item = if hidden { Value::from("***") } else { sanitize(item) };
            (key, item)
        }).collect()),
        Value::Array(items) => Value::Array(items.into_iter().map(sanitize).collect()),
        other => other,
    }
}

/// A failed log write is reported on the console but never fails the request.
pub async fn write(action: &str, actor: Option<Uuid>, detail: Value) {
    let detail = sanitize(detail).to_string();
    let actor = actor.map(|id| id.to_string());
    let address = REMOTE_ADDR.try_with(Clone::clone).ok().flatten();
    let result = async {
        let mut db = database::connect_test_database().await?;
        db.execute(
            "INSERT INTO dbo.Audit_logs ([Action],CreatedAt,User_id,Detail_json,Remote_addr) VALUES (@P1,SYSDATETIMEOFFSET(),@P2,@P3,@P4)",
            &[&action, &actor, &detail, &address],
        ).await.map_err(|e| e.to_string())?;
        Ok::<_, String>(())
    }.await;
    if let Err(error) = result { eprintln!("audit log: {error}"); }
}

/// The Flask endpoint and operation that a Rust route corresponds to.
fn flask_name(method: &Method, route: Option<&str>) -> (String, String) {
    let Some(route) = route else { return ("system".to_owned(), method.as_str().to_lowercase()) };
    let (endpoint, operation) = match (method.as_str(), route) {
        ("POST", "/api/documents") => ("annotation_edit_upload_pdf", "post"),
        ("DELETE", "/api/documents/{id}") => ("bp_index_doc_tool", "delete"),
        ("PUT", "/api/documents/{id}/notes") => ("annotation_edit_save", "post"),
        ("POST", "/api/documents/{id}/insert-page") => ("annotation_edit_add_blank_page", "post"),
        ("POST", "/api/documents/{id}/delete-page") => ("annotation_edit_delete_page", "post"),
        ("POST", "/api/documents/{id}/export") => ("annotation_edit_save", "post"),
        ("POST", "/api/versions") => ("bp_docVersion_docVersion", "upload"),
        ("PATCH", "/api/versions/{id}") => ("bp_docVersion_docVersion_tool", "edit"),
        ("DELETE", "/api/versions/{id}") => ("bp_docVersion_docVersion_tool", "delete"),
        ("GET", "/api/versions/{id}") => ("bp_docVersion_docVersion_tool", "get"),
        ("POST", "/api/mapping/records") => ("bp_mapping_doc_mapping", "post"),
        ("POST", "/api/mapping/history/{id}/publish") => ("bp_mapping_mapping_tool", "toggle_publish"),
        ("DELETE", "/api/mapping/history/{id}") => ("bp_mapping_mapping_tool", "delete"),
        ("GET", "/api/mapping/history/{id}/csv") => ("bp_mapping_mapping_action", "get"),
        ("GET", "/mapping/diff/{id}") => ("bp_mapping_mapping_diff", "get"),
        ("GET", "/mapping/diff/{id}/pdf/{side}") => ("bp_mapping_mapping_diff_pdf", "get"),
        ("POST", "/api/transfers/run") => ("bp_notes_migrate_pdf_api", "migrate"),
        ("POST", "/api/transfers/batch_download") => ("bp_notes_notes_action", "batch_download"),
        ("DELETE", "/api/transfers/{id}") => ("bp_notes_notes_action", "delete"),
        ("GET", "/api/transfers/{id}") => ("bp_notes_notes_action", "get"),
        (_, "/admin/manage_user") => ("auth_manage_user", "post"),
        _ => {
            let words: Vec<_> = route.split(|c: char| !c.is_ascii_alphanumeric() && c != '_').filter(|w| !w.is_empty()).collect();
            let name = if words.is_empty() { "index".to_owned() } else { words.join("_") };
            return (name, method.as_str().to_lowercase());
        }
    };
    (endpoint.to_owned(), operation.to_owned())
}

/// These write their own entries, or are used before signing in.
fn logs_itself(path: &str) -> bool {
    matches!(path, "/login" | "/logout" | "/profile" | "/forgot-password" | "/reset-password" | "/favicon.ico")
        || path.starts_with("/profile/")
}

fn is_small_json(headers: &HeaderMap) -> bool {
    let text = |name| headers.get(name).and_then(|v| v.to_str().ok());
    text(header::CONTENT_TYPE).is_some_and(|v| v.starts_with("application/json"))
        && text(header::CONTENT_LENGTH).and_then(|v| v.parse::<usize>().ok()).is_some_and(|n| n <= MAX_JSON_BYTES)
}

/// Behind IIS every connection comes from this computer; IIS adds the real
/// address as the last X-Forwarded-For entry. Earlier entries are the user's own claim.
fn client_address(peer: IpAddr, forwarded: Option<&str>, trust_proxy: bool) -> IpAddr {
    if !trust_proxy || !peer.is_loopback() { return peer; }
    let last = forwarded.and_then(|v| v.rsplit(',').next()).map(str::trim).unwrap_or("");
    last.parse::<IpAddr>().ok()
        .or_else(|| last.parse::<SocketAddr>().ok().map(|a| a.ip()))
        .or_else(|| last.trim_matches(['[', ']']).parse().ok())
        .unwrap_or(peer)
}

/// Records changes, downloads and errors of signed-in users.
pub async fn record(State(state): State<AppState>, request: Request, next: Next) -> Response {
    let forwarded = request.headers().get_all("x-forwarded-for").iter().next_back().and_then(|v| v.to_str().ok());
    let address = request.extensions().get::<ConnectInfo<SocketAddr>>().map(|info| client_address(info.0.ip(), forwarded, crate::setting_on("NOTEBOOK_RUST_TRUST_PROXY")).to_string());
    REMOTE_ADDR.scope(address, async move {
        let actor = layout::session_id(&state, request.headers());
        let path = request.uri().path().to_owned();
        if actor.is_none() || logs_itself(&path) { return next.run(request).await; }

        let method = request.method().clone();
        let query = request.uri().query().map(str::to_owned);
        let route = request.extensions().get::<MatchedPath>().map(|p| p.as_str().to_owned());
        let mut sent = None;
        let request = if is_small_json(request.headers()) {
            let (parts, body) = request.into_parts();
            // An unreadable body reaches the handler empty, which rejects it.
            let bytes = to_bytes(body, MAX_JSON_BYTES).await.unwrap_or_default();
            sent = serde_json::from_slice::<Value>(&bytes).ok();
            Request::from_parts(parts, Body::from(bytes))
        } else { request };

        let mut response = next.run(request).await;
        let status = response.status();
        let failed = status.is_client_error() || status.is_server_error();
        let changes = matches!(method, Method::POST | Method::PUT | Method::PATCH | Method::DELETE);
        let attachment = response.headers().get(header::CONTENT_DISPOSITION)
            .is_some_and(|v| v.as_bytes().to_ascii_lowercase().starts_with(b"attachment"));
        if !failed && !changes && !attachment { return response; }

        let (endpoint, mut operation) = flask_name(&method, route.as_deref());
        if let Some(name) = sent.as_ref().and_then(|v| v.get("action")).and_then(Value::as_str) {
            operation = name.trim().to_lowercase().chars().filter(|c| c.is_ascii_alphanumeric() || *c == '_').take(40).collect();
        }
        let mut detail = json!({"endpoint": endpoint, "method": method.as_str(), "path": path, "status_code": status.as_u16()});
        if let Some(query) = query { detail["query"] = Value::from(query); }
        if let Some(sent) = sent { detail["json"] = sent; }
        if let Some(Files(name)) = response.extensions().get::<Files>() { detail["files"] = Value::from(name.clone()); }
        if failed {
            let (parts, body) = response.into_parts();
            let bytes = to_bytes(body, usize::MAX).await.unwrap_or_default();
            detail["response_body"] = Value::from(String::from_utf8_lossy(&bytes).chars().take(4000).collect::<String>());
            response = Response::from_parts(parts, Body::from(bytes));
        }
        let suffix = if failed { "error" } else if changes { &operation } else { "download" };
        write(&format!("{endpoint}_{suffix}"), actor, detail).await;
        response
    }).await
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn masks_only_the_named_fields() {
        let input = json!({"password": "x", "Code": "123456", "password_changed": true, "list": [{"token": "t", "name": "n"}]});
        assert_eq!(sanitize(input), json!({"password": "***", "Code": "***", "password_changed": true, "list": [{"token": "***", "name": "n"}]}));
    }

    #[test]
    fn the_logged_address_comes_from_iis_only() {
        let (local, other) = ("127.0.0.1".parse().unwrap(), "10.1.1.9".parse().unwrap());
        let seen = |peer, header, trust| client_address(peer, header, trust).to_string();
        assert_eq!(seen(local, Some("1.1.1.1, 10.2.3.4:51234"), true), "10.2.3.4");
        assert_eq!(seen(local, Some("[2001:db8::5]:443"), true), "2001:db8::5");
        assert_eq!(seen(local, Some("10.2.3.4"), false), "127.0.0.1");
        assert_eq!(seen(other, Some("10.2.3.4"), true), "10.1.1.9");
        assert_eq!(seen(local, Some("nonsense"), true), "127.0.0.1");
        assert_eq!(seen(local, None, true), "127.0.0.1");
    }

    #[test]
    fn routes_use_flask_names() {
        assert_eq!(flask_name(&Method::DELETE, Some("/api/transfers/{id}")), ("bp_notes_notes_action".into(), "delete".into()));
        assert_eq!(flask_name(&Method::POST, Some("/api/mapping/compare")), ("api_mapping_compare".into(), "post".into()));
        assert_eq!(flask_name(&Method::GET, None).0, "system");
    }
}
