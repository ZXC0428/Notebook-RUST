//! Server-side page layout equivalent to Notebook-Flask's `templates/base.html`.
//!
//! Each page template under `templates/pages/` holds the Flask `content` block,
//! optionally followed by `<!--EXTRA_JS-->` and the Flask `extra_js` block.

use axum::{
    http::{header, HeaderMap},
    response::{Html, IntoResponse, Redirect, Response},
};
use uuid::Uuid;

use crate::{auth, database, AppState};

const BASE: &str = include_str!("../templates/base.html");
const EXTRA_JS_MARKER: &str = "<!--EXTRA_JS-->";

pub struct NavUser {
    pub id: Uuid,
    pub user_id: String,
    pub name: String,
    pub position: String,
    pub location: String,
}

impl NavUser {
    pub fn is_admin(&self) -> bool {
        self.position == "Admin"
    }
    pub fn is_manager(&self) -> bool {
        self.position == "Admin" || self.position == "CTR"
    }
}

pub fn session_id(state: &AppState, headers: &HeaderMap) -> Option<Uuid> {
    let secret = state.session_key.as_deref()?;
    let cookie = headers.get(header::COOKIE)?.to_str().ok()?;
    let now = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).ok()?.as_secs();
    auth::session_user_id(cookie, secret, now)
}

/// Looks up the signed-in user. `Err` carries the response to send instead
/// (a redirect to the login page, or a service error).
pub async fn require_user(state: &AppState, headers: &HeaderMap) -> Result<NavUser, Response> {
    let Some(id) = session_id(state, headers) else {
        return Err(Redirect::to("/login").into_response());
    };
    let result = async {
        let mut db = database::connect_test_database().await?;
        let rows = db
            .query("SELECT UserID,Name,Position,COALESCE(Location,N'') AS Location FROM dbo.Users WHERE ID=@P1", &[&id])
            .await
            .map_err(|e| e.to_string())?
            .into_first_result()
            .await
            .map_err(|e| e.to_string())?;
        Ok::<_, String>(rows.first().map(|r| NavUser {
            id,
            user_id: r.get::<&str, _>("UserID").unwrap_or("").to_owned(),
            name: r.get::<&str, _>("Name").unwrap_or("").to_owned(),
            position: r.get::<&str, _>("Position").unwrap_or("").to_owned(),
            location: r.get::<&str, _>("Location").unwrap_or("").to_owned(),
        }))
    }
    .await;
    match result {
        Ok(Some(user)) => Ok(user),
        Ok(None) => Err(Redirect::to("/login").into_response()),
        Err(error) => {
            eprintln!("page user lookup failed: {error}");
            Err((
                axum::http::StatusCode::SERVICE_UNAVAILABLE,
                Html("<p>資料庫暫時無法使用，請稍後再試。</p><a href=\"/login\">返回登入</a>"),
            )
                .into_response())
        }
    }
}

pub fn conditional(page: &str, name: &str, keep: bool) -> String {
    let (open, close) = (format!("<!--{name}-->"), format!("<!--/{name}-->"));
    let mut out = String::with_capacity(page.len());
    let mut rest = page;
    while let Some(start) = rest.find(&open) {
        out.push_str(&rest[..start]);
        let after = &rest[start + open.len()..];
        let Some(end) = after.find(&close) else {
            rest = after;
            break;
        };
        if keep {
            out.push_str(&after[..end]);
        }
        rest = &after[end + close.len()..];
    }
    out.push_str(rest);
    out
}

pub fn escape(value: &str) -> String {
    value
        .replace('&', "&amp;")
        .replace('<', "&lt;")
        .replace('>', "&gt;")
        .replace('"', "&quot;")
        .replace('\'', "&#39;")
}

/// Renders a page inside the shared layout.
/// `path` decides which navigation link is active, as `request.path` does in Flask.
pub fn render(user: &NavUser, path: &str, title: &str, extra_css: &str, page: &str) -> Response {
    // `<!--MANAGER-->…<!--/MANAGER-->` is the Rust form of Flask's
    // `{% if session.Position == 'Admin' or session.Position == 'CTR' %}`.
    let page = conditional(page, "MANAGER", user.is_manager());
    let (content, extra_js) = page.split_once(EXTRA_JS_MARKER).unwrap_or((&page, ""));
    let active = |prefix: &str| if path.starts_with(prefix) { "active" } else { "" };
    let admin_links = if user.is_admin() {
        format!(
            "                    <li class=\"nav-item\">\n                        <a class=\"nav-link {}\" href=\"/admin/users\" data-text=\"使用者管理\">使用者管理</a>\n                    </li>\n                    <li class=\"nav-item\">\n                        <a class=\"nav-link {}\" href=\"/admin/system_log\" data-text=\"系統日誌\">系統日誌</a>\n                    </li>",
            if path == "/admin/users" { "active" } else { "" },
            if path == "/admin/system_log" { "active" } else { "" },
        )
    } else {
        String::new()
    };
    let avatar = user.name.chars().next().map(String::from).unwrap_or_else(|| "U".to_owned());
    // Values the page scripts need; Flask templates read them from the session.
    let user_json = serde_json::json!({"user_id": user.user_id, "name": user.name, "position": user.position})
        .to_string()
        .replace("</", "<\\/");
    let session_js = format!(
        "    <script>window.__currentUser={user_json};window.__isAdmin={};window.__isManager={};</script>\n",
        user.is_admin(),
        user.is_manager(),
    );
    let html = BASE
        .replace("{{TITLE}}", &escape(title))
        .replace("{{EXTRA_CSS}}", extra_css)
        .replace("{{ACTIVE_DOCVERSION}}", active("/docVersion"))
        .replace("{{ACTIVE_MAPPING}}", active("/mapping"))
        .replace("{{ACTIVE_NOTES}}", active("/notes"))
        .replace("{{ADMIN_LINKS}}", &admin_links)
        .replace("{{AVATAR}}", &escape(&avatar))
        .replace("{{NAME}}", &escape(&user.name))
        .replace("{{USER_ID}}", &escape(&user.user_id))
        .replace("{{POSITION}}", &escape(&user.position))
        .replace("{{PROFILE_URL}}", "/profile")
        // Inserted last so page text containing a placeholder is left alone.
        .replace("{{EXTRA_JS}}", &format!("{session_js}{extra_js}"))
        .replace("{{CONTENT}}", content);
    Html(html).into_response()
}

/// A `Content-Disposition` value that keeps Chinese file names; `kind` is `inline` or `attachment`.
pub fn disposition(kind: &str, name: &str) -> String {
    let name: String = name.bytes().map(|b| if b.is_ascii_alphanumeric() || b"-._".contains(&b) { (b as char).to_string() } else { format!("%{b:02X}") }).collect();
    format!("{kind}; filename*=UTF-8''{name}")
}
